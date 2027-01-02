//! Native Adobe Premiere Pro & Media Encoder Video Effect: `Ars Subtitles`
//! (`ARS Pr Subtitles`, category `Ars`, entry point `ArsSubEffectMain`).
//!
//! Renders embedded MKV/WebM/MP4 subtitle streams (auto-detected from the clip's source file
//! via `PF_UtilitySuite::GetFileName`) or a user-picked `.srt`/`.ass`/`.vtt` file (stored in
//! flattened `sequence_data` for project save/load) directly onto `BGRA_4444_8u` or
//! `ARGB_4444_8u` frames, synced accurately across timeline cuts via `GetClipStart`.

#![allow(non_snake_case, non_upper_case_globals)]

use crate::pipl::{SUB_FX_OUT_FLAGS, SUB_FX_OUT_FLAGS2, SUB_FX_VERSION};
use crate::pixel::{StridedFrameMut, copy_cstr, copy_world_8u};
use crate::pr_host::{
    alloc_handle_with_bytes, cached_ffmpeg_pair, compute_source_time_secs, dispose_handle,
    downsample_factors, get_clip_source_path, get_filter_instance_id, log_line, query_clip_timing,
    query_pixel_layout, read_locked_handle_bytes, register_premiere_pixel_formats,
    write_locked_handle_in_place,
};
use crate::sub_render::{
    cached_font_stack, composite_subtitle, find_active_text, rasterize_subtitle,
};
use ars::media::sub_cues::{self, SubCue};
use premiere_sys::{
    A_char, A_long, PF_ChangeFlag_CHANGED_VALUE, PF_Cmd, PF_Cmd_ABOUT,
    PF_Cmd_GET_FLATTENED_SEQUENCE_DATA, PF_Cmd_GLOBAL_SETUP, PF_Cmd_PARAMS_SETUP, PF_Cmd_RENDER,
    PF_Cmd_SEQUENCE_FLATTEN, PF_Cmd_SEQUENCE_RESETUP, PF_Cmd_SEQUENCE_SETDOWN,
    PF_Cmd_SEQUENCE_SETUP, PF_Cmd_USER_CHANGED_PARAM, PF_Err, PF_Err_NONE, PF_InData, PF_LayerDef,
    PF_OutData, PF_OutFlag_FORCE_RERENDER, PF_OutFlag_REFRESH_UI, PF_OutFlags, PF_OutFlags2,
    PF_Param_BUTTON, PF_Param_FLOAT_SLIDER, PF_Param_SLIDER, PF_ParamDef,
    PF_ParamFlag_CANNOT_TIME_VARY, PF_ParamFlag_SUPERVISE, PF_Precision, PF_Precision_HUNDREDTHS,
    PF_Precision_INTEGER, PF_Precision_TENTHS, PF_UserChangedParamExtra,
    PF_ValueDisplayFlag_PERCENT, PF_ValueDisplayFlag_PIXEL, PF_ValueDisplayFlags,
};
use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::UNIX_EPOCH;

const PARAM_TRACK: usize = 1;
const PARAM_PICK_FILE: usize = 2;
const PARAM_FONT_SIZE: usize = 3;
const PARAM_Y_POS: usize = 4;
const PARAM_OUTLINE: usize = 5;
const PARAM_TIME_OFFSET: usize = 6;
const NUM_SUB_PARAMS: usize = 6;

// ---------------------------------------------------------------------------
// Flattened sequence_data persistence for user-picked .srt / .ass / .vtt path
// ---------------------------------------------------------------------------

const SUB_SEQ_MAGIC: [u8; 4] = *b"ARS1";
const SUB_SEQ_VERSION: u32 = 1;
const MAX_PATH_BYTES: usize = 1024;
/// Fixed flat buffer size: 4 (magic) + 4 (version) + 1 (is_flat) + 3 (pad) + 4 (len) + 1024 (utf8) = 1040 bytes.
pub const SUB_SEQ_FLAT_SIZE: usize = 16 + MAX_PATH_BYTES;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SubSeqData {
    pub external_sub_path: String,
}

impl SubSeqData {
    /// Encodes `SubSeqData` into a self-contained flat byte buffer (zero pointers) suitable for
    /// Premiere Pro / AME project save, clip duplication, and `PF_Cmd_GET_FLATTENED_SEQUENCE_DATA`.
    pub fn encode_flat(&self) -> [u8; SUB_SEQ_FLAT_SIZE] {
        let mut buf = [0u8; SUB_SEQ_FLAT_SIZE];
        buf[0..4].copy_from_slice(&SUB_SEQ_MAGIC);
        buf[4..8].copy_from_slice(&SUB_SEQ_VERSION.to_le_bytes());
        buf[8] = 1; // is_flat = true
        let raw = self.external_sub_path.as_bytes();
        // Truncate cleanly at a UTF-8 char boundary if path exceeds MAX_PATH_BYTES.
        let mut len = raw.len().min(MAX_PATH_BYTES);
        while len > 0 && !self.external_sub_path.is_char_boundary(len) {
            len -= 1;
        }
        buf[12..16].copy_from_slice(&(len as u32).to_le_bytes());
        buf[16..16 + len].copy_from_slice(&raw[..len]);
        buf
    }

    /// Decodes a flat byte slice back into `SubSeqData`, returning `Default` if invalid/corrupt.
    pub fn decode_flat(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < 16 || bytes[0..4] != SUB_SEQ_MAGIC {
            return None;
        }
        let ver = u32::from_le_bytes(bytes[4..8].try_into().ok()?);
        if ver != SUB_SEQ_VERSION {
            return None;
        }
        let len = u32::from_le_bytes(bytes[12..16].try_into().ok()?) as usize;
        if len > MAX_PATH_BYTES || 16 + len > bytes.len() {
            return None;
        }
        let path_str = std::str::from_utf8(&bytes[16..16 + len]).ok()?;
        Some(Self {
            external_sub_path: path_str.to_owned(),
        })
    }
}

/// Fallback per-instance external path map (guards against hosts that clone/delay `sequence_data`).
static INSTANCE_SUB_PATHS: OnceLock<Mutex<HashMap<i32, PathBuf>>> = OnceLock::new();

fn remember_instance_sub_path(instance_id: i32, path: PathBuf) {
    let map = INSTANCE_SUB_PATHS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut g = map.lock().unwrap_or_else(|e| e.into_inner());
    if g.len() >= 64 {
        g.clear();
    }
    g.insert(instance_id, path);
}

fn lookup_instance_sub_path(instance_id: i32) -> Option<PathBuf> {
    INSTANCE_SUB_PATHS.get().and_then(|m| {
        m.lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&instance_id)
            .cloned()
    })
}

// ---------------------------------------------------------------------------
// Bounded (path, mtime, track_idx) subtitle cue cache (zero per-frame FFmpeg!)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct EmbeddedCacheKey {
    norm_path: PathBuf,
    mtime_secs: u64,
    mtime_nanos: u32,
    track_idx: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct ExternalCacheKey {
    norm_path: PathBuf,
    mtime_secs: u64,
    mtime_nanos: u32,
}

const MAX_EMBEDDED_CACHE: usize = 24;
const MAX_WINDOW_CACHE: usize = 32;
const MAX_EXTERNAL_CACHE: usize = 24;

type WindowEntry = (f64, f64, Arc<Vec<SubCue>>);

static EMBEDDED_CUES: OnceLock<Mutex<HashMap<EmbeddedCacheKey, Arc<Vec<SubCue>>>>> =
    OnceLock::new();
static WINDOW_CUES: OnceLock<Mutex<HashMap<EmbeddedCacheKey, WindowEntry>>> = OnceLock::new();
static EXTRACTING: OnceLock<Mutex<HashSet<EmbeddedCacheKey>>> = OnceLock::new();
static EXTERNAL_CUES: OnceLock<Mutex<HashMap<ExternalCacheKey, Arc<Vec<SubCue>>>>> =
    OnceLock::new();

fn norm_key(path: &Path) -> PathBuf {
    PathBuf::from(path.to_string_lossy().to_ascii_lowercase())
}

fn file_mtime_stamp(path: &Path) -> (u64, u32) {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| (d.as_secs(), d.subsec_nanos()))
        .unwrap_or((0, 0))
}

fn load_external_cues_cached(path: &Path) -> Option<Arc<Vec<SubCue>>> {
    if !path.is_file() {
        return None;
    }
    let (mtime_secs, mtime_nanos) = file_mtime_stamp(path);
    let key = ExternalCacheKey {
        norm_path: norm_key(path),
        mtime_secs,
        mtime_nanos,
    };
    let map = EXTERNAL_CUES.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(hit) = map
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&key)
        .cloned()
    {
        return if hit.is_empty() { None } else { Some(hit) };
    }

    let mut cues = sub_cues::parse_subtitle_file(path).unwrap_or_default();
    cues.sort_by(|a, b| a.start_secs.total_cmp(&b.start_secs));
    let arc = Arc::new(cues);
    let mut g = map.lock().unwrap_or_else(|e| e.into_inner());
    if g.len() >= MAX_EXTERNAL_CACHE {
        g.clear();
    }
    g.insert(key, Arc::clone(&arc));
    if arc.is_empty() { None } else { Some(arc) }
}

fn spawn_full_embedded_extract(ffmpeg: PathBuf, source: PathBuf, key: EmbeddedCacheKey) {
    let set = EXTRACTING.get_or_init(|| Mutex::new(HashSet::new()));
    {
        let mut g = set.lock().unwrap_or_else(|e| e.into_inner());
        if !g.insert(key.clone()) {
            return;
        }
    }
    std::thread::spawn(move || {
        let mut extracted =
            sub_cues::extract_embedded_cues(&ffmpeg, &source, key.track_idx).unwrap_or_default();
        extracted.sort_by(|a, b| a.start_secs.total_cmp(&b.start_secs));
        let emb_map = EMBEDDED_CUES.get_or_init(|| Mutex::new(HashMap::new()));
        {
            let mut g = emb_map.lock().unwrap_or_else(|e| e.into_inner());
            if g.len() >= MAX_EMBEDDED_CACHE {
                g.clear();
            }
            g.insert(key.clone(), Arc::new(extracted));
        }
        if let Some(set) = EXTRACTING.get() {
            set.lock().unwrap_or_else(|e| e.into_inner()).remove(&key);
        }
    });
}

fn get_embedded_cues_cached(
    source: &Path,
    track_idx: usize,
    t_secs: f64,
) -> Option<Arc<Vec<SubCue>>> {
    if !source.is_file() {
        return None;
    }
    let (mtime_secs, mtime_nanos) = file_mtime_stamp(source);
    let key = EmbeddedCacheKey {
        norm_path: norm_key(source),
        mtime_secs,
        mtime_nanos,
        track_idx,
    };

    let emb_map = EMBEDDED_CUES.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(hit) = emb_map
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&key)
        .cloned()
    {
        return if hit.is_empty() { None } else { Some(hit) };
    }

    let (ffmpeg, _) = cached_ffmpeg_pair()?;
    let win_map = WINDOW_CUES.get_or_init(|| Mutex::new(HashMap::new()));
    let win_hit = win_map
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&key)
        .filter(|(lo, hi, _)| t_secs >= *lo && t_secs <= *hi)
        .map(|(_, _, c)| Arc::clone(c));

    spawn_full_embedded_extract(ffmpeg.clone(), source.to_path_buf(), key.clone());

    if let Some(cues) = win_hit {
        return if cues.is_empty() { None } else { Some(cues) };
    }

    // Fast range seek around current playhead so the first frame renders immediately while
    // full-file extraction completes in the background.
    let lo = (t_secs - 20.0).max(0.0);
    let hi = (t_secs + 120.0).max(lo + 60.0);
    let mut extracted =
        sub_cues::extract_embedded_cues_range(ffmpeg, source, track_idx, Some((lo, hi)))
            .unwrap_or_default();
    extracted.sort_by(|a, b| a.start_secs.total_cmp(&b.start_secs));
    let arc = Arc::new(extracted);
    {
        let mut g = win_map.lock().unwrap_or_else(|e| e.into_inner());
        if g.len() >= MAX_WINDOW_CACHE {
            g.clear();
        }
        g.insert(key, (lo, hi, Arc::clone(&arc)));
    }
    if arc.is_empty() { None } else { Some(arc) }
}

fn resolve_cues(
    clip_source: Option<&Path>,
    external_path: Option<&Path>,
    track_param: i32,
    t_secs: f64,
) -> Option<Arc<Vec<SubCue>>> {
    if track_param <= 0 {
        // Track 0 = Auto: prefer user-picked external file if set, else first embedded track (0).
        if let Some(ext) = external_path
            && let Some(cues) = load_external_cues_cached(ext)
        {
            return Some(cues);
        }
        if let Some(src) = clip_source {
            return get_embedded_cues_cached(src, 0, t_secs);
        }
        None
    } else {
        // Track 1..N = specific embedded subtitle track (0-based = track_param - 1),
        // falling back to external subtitle file if embedded track is absent.
        let stream_idx = (track_param - 1) as usize;
        if let Some(src) = clip_source
            && let Some(cues) = get_embedded_cues_cached(src, stream_idx, t_secs)
        {
            return Some(cues);
        }
        external_path.and_then(load_external_cues_cached)
    }
}

// ---------------------------------------------------------------------------
// Effect Command Handlers
// ---------------------------------------------------------------------------

unsafe fn read_seq_data(in_data: *const PF_InData) -> SubSeqData {
    if !in_data.is_null()
        && let Some(bytes) = unsafe { read_locked_handle_bytes(in_data, (*in_data).sequence_data) }
        && let Some(decoded) = SubSeqData::decode_flat(&bytes)
    {
        return decoded;
    }
    if let Some(id) = unsafe { get_filter_instance_id(in_data) }
        && let Some(p) = lookup_instance_sub_path(id)
    {
        return SubSeqData {
            external_sub_path: p.to_string_lossy().into_owned(),
        };
    }
    SubSeqData::default()
}

unsafe fn params_setup(in_data: *mut PF_InData, out_data: *mut PF_OutData) -> PF_Err {
    let Some(add_param) = (unsafe { (*in_data).inter.add_param }) else {
        return 1;
    };

    // 1. Track (0 = Auto / first track or picked file, 1..16 = specific embedded track)
    {
        let mut def: PF_ParamDef = unsafe { std::mem::zeroed() };
        def.param_type = PF_Param_SLIDER;
        def.uu.id = PARAM_TRACK as A_long;
        def.flags = PF_ParamFlag_CANNOT_TIME_VARY;
        copy_cstr(&mut def.name_do_not_use_directly, "Track (0=Auto)");
        def.u.sd.valid_min = 0;
        def.u.sd.valid_max = 16;
        def.u.sd.slider_min = 0;
        def.u.sd.slider_max = 8;
        def.u.sd.dephault = 0;
        def.u.sd.value = 0;
        let err = unsafe { add_param((*in_data).effect_ref, -1, &mut def) };
        if err != PF_Err_NONE {
            return err;
        }
    }

    // 2. Subtitle File Picker Button (.srt / .ass / .vtt)
    {
        let mut def: PF_ParamDef = unsafe { std::mem::zeroed() };
        def.param_type = PF_Param_BUTTON;
        def.uu.id = PARAM_PICK_FILE as A_long;
        def.flags = PF_ParamFlag_SUPERVISE | PF_ParamFlag_CANNOT_TIME_VARY;
        copy_cstr(&mut def.name_do_not_use_directly, "Subtitle File");
        def.u.button_d.u.namesptr = c"Browse .srt / .ass / .vtt".as_ptr() as *const A_char;
        let err = unsafe { add_param((*in_data).effect_ref, -1, &mut def) };
        if err != PF_Err_NONE {
            return err;
        }
    }

    // 3. Font Size (16..160, default 48)
    {
        let mut def: PF_ParamDef = unsafe { std::mem::zeroed() };
        def.param_type = PF_Param_FLOAT_SLIDER;
        def.uu.id = PARAM_FONT_SIZE as A_long;
        copy_cstr(&mut def.name_do_not_use_directly, "Font Size");
        def.u.fs_d.valid_min = 16.0;
        def.u.fs_d.valid_max = 160.0;
        def.u.fs_d.slider_min = 16.0;
        def.u.fs_d.slider_max = 160.0;
        def.u.fs_d.dephault = 48.0;
        def.u.fs_d.value = 48.0;
        def.u.fs_d.precision = PF_Precision_INTEGER as PF_Precision;
        def.u.fs_d.display_flags = PF_ValueDisplayFlag_PIXEL as PF_ValueDisplayFlags;
        let err = unsafe { add_param((*in_data).effect_ref, -1, &mut def) };
        if err != PF_Err_NONE {
            return err;
        }
    }

    // 4. Y Position % (5..98, default 86)
    {
        let mut def: PF_ParamDef = unsafe { std::mem::zeroed() };
        def.param_type = PF_Param_FLOAT_SLIDER;
        def.uu.id = PARAM_Y_POS as A_long;
        copy_cstr(&mut def.name_do_not_use_directly, "Y Position");
        def.u.fs_d.valid_min = 5.0;
        def.u.fs_d.valid_max = 98.0;
        def.u.fs_d.slider_min = 5.0;
        def.u.fs_d.slider_max = 98.0;
        def.u.fs_d.dephault = 86.0;
        def.u.fs_d.value = 86.0;
        def.u.fs_d.precision = PF_Precision_INTEGER as PF_Precision;
        def.u.fs_d.display_flags = PF_ValueDisplayFlag_PERCENT as PF_ValueDisplayFlags;
        let err = unsafe { add_param((*in_data).effect_ref, -1, &mut def) };
        if err != PF_Err_NONE {
            return err;
        }
    }

    // 5. Outline px (0..12, default 3)
    {
        let mut def: PF_ParamDef = unsafe { std::mem::zeroed() };
        def.param_type = PF_Param_FLOAT_SLIDER;
        def.uu.id = PARAM_OUTLINE as A_long;
        copy_cstr(&mut def.name_do_not_use_directly, "Outline");
        def.u.fs_d.valid_min = 0.0;
        def.u.fs_d.valid_max = 12.0;
        def.u.fs_d.slider_min = 0.0;
        def.u.fs_d.slider_max = 12.0;
        def.u.fs_d.dephault = 3.0;
        def.u.fs_d.value = 3.0;
        def.u.fs_d.precision = PF_Precision_TENTHS as PF_Precision;
        def.u.fs_d.display_flags = PF_ValueDisplayFlag_PIXEL as PF_ValueDisplayFlags;
        let err = unsafe { add_param((*in_data).effect_ref, -1, &mut def) };
        if err != PF_Err_NONE {
            return err;
        }
    }

    // 6. Time Offset sec (-60..60, default 0)
    {
        let mut def: PF_ParamDef = unsafe { std::mem::zeroed() };
        def.param_type = PF_Param_FLOAT_SLIDER;
        def.uu.id = PARAM_TIME_OFFSET as A_long;
        copy_cstr(&mut def.name_do_not_use_directly, "Time Offset (s)");
        def.u.fs_d.valid_min = -60.0;
        def.u.fs_d.valid_max = 60.0;
        def.u.fs_d.slider_min = -10.0;
        def.u.fs_d.slider_max = 10.0;
        def.u.fs_d.dephault = 0.0;
        def.u.fs_d.value = 0.0;
        def.u.fs_d.precision = PF_Precision_HUNDREDTHS as PF_Precision;
        let err = unsafe { add_param((*in_data).effect_ref, -1, &mut def) };
        if err != PF_Err_NONE {
            return err;
        }
    }

    unsafe {
        (*out_data).num_params = (1 + NUM_SUB_PARAMS) as A_long;
    }
    PF_Err_NONE
}

unsafe fn sequence_setup(in_data: *mut PF_InData, out_data: *mut PF_OutData) -> PF_Err {
    let flat = SubSeqData::default().encode_flat();
    let h = unsafe { alloc_handle_with_bytes(in_data, &flat) };
    unsafe {
        (*out_data).sequence_data = h;
    }
    PF_Err_NONE
}

unsafe fn sequence_resetup(in_data: *mut PF_InData, out_data: *mut PF_OutData) -> PF_Err {
    let seq = if let Some(bytes) =
        unsafe { read_locked_handle_bytes(in_data, (*in_data).sequence_data) }
    {
        SubSeqData::decode_flat(&bytes).unwrap_or_default()
    } else {
        SubSeqData::default()
    };
    if !seq.external_sub_path.is_empty()
        && let Some(id) = unsafe { get_filter_instance_id(in_data) }
    {
        remember_instance_sub_path(id, PathBuf::from(&seq.external_sub_path));
    }
    let flat = seq.encode_flat();
    let new_h = unsafe { alloc_handle_with_bytes(in_data, &flat) };
    if !new_h.is_null() {
        let old_h = unsafe { (*in_data).sequence_data };
        if !old_h.is_null() {
            unsafe { dispose_handle(in_data, old_h) };
        }
        unsafe {
            (*out_data).sequence_data = new_h;
        }
    } else {
        unsafe {
            (*out_data).sequence_data = (*in_data).sequence_data;
        }
    }
    PF_Err_NONE
}

unsafe fn sequence_flatten(in_data: *mut PF_InData, out_data: *mut PF_OutData) -> PF_Err {
    let seq = unsafe { read_seq_data(in_data) };
    let flat = seq.encode_flat();
    let new_h = unsafe { alloc_handle_with_bytes(in_data, &flat) };
    if !new_h.is_null() {
        let old_h = unsafe { (*in_data).sequence_data };
        if !old_h.is_null() {
            unsafe { dispose_handle(in_data, old_h) };
        }
        unsafe {
            (*out_data).sequence_data = new_h;
        }
    }
    PF_Err_NONE
}

unsafe fn get_flattened_sequence_data(
    in_data: *mut PF_InData,
    out_data: *mut PF_OutData,
) -> PF_Err {
    let seq = unsafe { read_seq_data(in_data) };
    let flat = seq.encode_flat();
    // Ownership of this independent copy transfers to the host; do NOT dispose in_data.sequence_data.
    let copy_h = unsafe { alloc_handle_with_bytes(in_data, &flat) };
    unsafe {
        (*out_data).sequence_data = copy_h;
    }
    PF_Err_NONE
}

unsafe fn sequence_setdown(in_data: *mut PF_InData, out_data: *mut PF_OutData) -> PF_Err {
    if let Some(id) = unsafe { get_filter_instance_id(in_data) }
        && let Some(map) = INSTANCE_SUB_PATHS.get()
    {
        map.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
    }
    let h = unsafe { (*in_data).sequence_data };
    if !h.is_null() {
        unsafe { dispose_handle(in_data, h) };
    }
    unsafe {
        (*out_data).sequence_data = ptr::null_mut();
    }
    PF_Err_NONE
}

unsafe fn user_changed_param(
    in_data: *mut PF_InData,
    out_data: *mut PF_OutData,
    params: *mut *mut PF_ParamDef,
    extra: *mut c_void,
) -> PF_Err {
    if extra.is_null() {
        return PF_Err_NONE;
    }
    let changed = unsafe { &*(extra as *const PF_UserChangedParamExtra) };
    if changed.param_index != PARAM_PICK_FILE as A_long {
        return PF_Err_NONE;
    }

    let picked = rfd::FileDialog::new()
        .set_title("Select Subtitle File")
        .add_filter("Subtitles", &["srt", "ass", "ssa", "vtt"])
        .pick_file();

    let Some(path) = picked else {
        return PF_Err_NONE;
    };

    let path_str = path.to_string_lossy().into_owned();
    let seq = SubSeqData {
        external_sub_path: path_str.clone(),
    };
    let flat = seq.encode_flat();
    let wrote = unsafe { write_locked_handle_in_place(in_data, (*in_data).sequence_data, &flat) };
    if !wrote {
        log_line(
            "Subtitles: sequence_data handle unavailable for in-place write; caching by instance ID",
        );
    }
    if let Some(id) = unsafe { get_filter_instance_id(in_data) } {
        remember_instance_sub_path(id, path.clone());
    }
    // Pre-parse cues into cache immediately so the first re-rendered frame is instant.
    let _ = load_external_cues_cached(&path);

    // Switch Track slider to 0 (Auto) so the picked external subtitle file displays immediately.
    if !params.is_null() {
        let p_track = unsafe { *params.add(PARAM_TRACK) };
        if !p_track.is_null() && unsafe { (*p_track).u.sd.value } != 0 {
            unsafe {
                (*p_track).u.sd.value = 0;
                (*p_track).uu.change_flags |= PF_ChangeFlag_CHANGED_VALUE;
            }
        }
    }

    unsafe {
        (*out_data).out_flags |= PF_OutFlag_FORCE_RERENDER | PF_OutFlag_REFRESH_UI;
    }
    log_line(&format!("Subtitles: loaded external file '{path_str}'"));
    PF_Err_NONE
}

unsafe fn render_frame(
    in_data: *mut PF_InData,
    params: *mut *mut PF_ParamDef,
    output: *mut PF_LayerDef,
) -> PF_Err {
    if in_data.is_null() || params.is_null() || output.is_null() {
        return PF_Err_NONE;
    }
    let src_param = unsafe { *params.add(0) };
    if src_param.is_null() {
        return PF_Err_NONE;
    }
    let src_world = unsafe { &(*src_param).u.ld as *const PF_LayerDef };
    unsafe { copy_world_8u(src_world, output) };

    let track = unsafe {
        let p = *params.add(PARAM_TRACK);
        if p.is_null() { 0 } else { (*p).u.sd.value }
    };
    let font_size = unsafe {
        let p = *params.add(PARAM_FONT_SIZE);
        if p.is_null() {
            48.0
        } else {
            (*p).u.fs_d.value as f32
        }
    };
    let y_pos = unsafe {
        let p = *params.add(PARAM_Y_POS);
        if p.is_null() {
            86.0
        } else {
            (*p).u.fs_d.value as f32
        }
    };
    let outline = unsafe {
        let p = *params.add(PARAM_OUTLINE);
        if p.is_null() {
            3.0
        } else {
            (*p).u.fs_d.value as f32
        }
    };
    let offset_s = unsafe {
        let p = *params.add(PARAM_TIME_OFFSET);
        if p.is_null() { 0.0 } else { (*p).u.fs_d.value }
    };

    let seq = unsafe { read_seq_data(in_data) };
    let external_path = if seq.external_sub_path.is_empty() {
        None
    } else {
        Some(PathBuf::from(&seq.external_sub_path))
    };
    let clip_source = unsafe { get_clip_source_path(in_data) };

    let timing = unsafe { query_clip_timing(in_data) };
    let t_secs = compute_source_time_secs(
        unsafe { (*in_data).current_time },
        unsafe { (*in_data).time_step },
        unsafe { (*in_data).time_scale },
        unsafe { (*in_data).total_time },
        timing,
        offset_s,
    );

    let Some(cues) = resolve_cues(
        clip_source.as_deref(),
        external_path.as_deref(),
        track,
        t_secs,
    ) else {
        return PF_Err_NONE;
    };
    let Some(text) = find_active_text(&cues, t_secs) else {
        return PF_Err_NONE;
    };
    let Some(font) = cached_font_stack() else {
        return PF_Err_NONE;
    };

    let layout = unsafe { query_pixel_layout(in_data, output) };
    let Some(mut frame) = (unsafe { StridedFrameMut::from_world(output, layout) }) else {
        return PF_Err_NONE;
    };
    let (_, ds_y) = unsafe { downsample_factors(in_data) };
    let max_text_w = ((frame.width as f32) * 0.88).round().max(32.0) as usize;
    if let Some(bmp) = rasterize_subtitle(font, &text, font_size * ds_y, outline * ds_y, max_text_w)
    {
        composite_subtitle(&mut frame, &bmp, y_pos);
    }
    PF_Err_NONE
}

/// Exported entry point for `16000 PiPL` (`Ars Subtitles`).
///
/// # Safety
/// Called directly by Adobe Premiere Pro, Adobe Media Encoder, or After Effects via the `eFKT` ABI.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ArsSubEffectMain(
    cmd: PF_Cmd,
    in_data: *mut PF_InData,
    out_data: *mut PF_OutData,
    params: *mut *mut PF_ParamDef,
    output: *mut PF_LayerDef,
    extra: *mut c_void,
) -> PF_Err {
    std::panic::catch_unwind(|| unsafe {
        if in_data.is_null() || out_data.is_null() {
            return PF_Err_NONE;
        }
        match cmd {
            PF_Cmd_ABOUT => {
                copy_cstr(
                    &mut (*out_data).return_msg,
                    "Ars Subtitles: Native embedded and external subtitle renderer for Premiere Pro.",
                );
                PF_Err_NONE
            }
            PF_Cmd_GLOBAL_SETUP => {
                (*out_data).my_version = SUB_FX_VERSION;
                (*out_data).out_flags = SUB_FX_OUT_FLAGS as PF_OutFlags;
                (*out_data).out_flags2 = SUB_FX_OUT_FLAGS2 as PF_OutFlags2;
                register_premiere_pixel_formats(in_data);
                log_line("Ars Subtitles effect initialized");
                PF_Err_NONE
            }
            PF_Cmd_PARAMS_SETUP => params_setup(in_data, out_data),
            PF_Cmd_SEQUENCE_SETUP => sequence_setup(in_data, out_data),
            PF_Cmd_SEQUENCE_RESETUP => sequence_resetup(in_data, out_data),
            PF_Cmd_SEQUENCE_FLATTEN => sequence_flatten(in_data, out_data),
            PF_Cmd_GET_FLATTENED_SEQUENCE_DATA => get_flattened_sequence_data(in_data, out_data),
            PF_Cmd_SEQUENCE_SETDOWN => sequence_setdown(in_data, out_data),
            PF_Cmd_USER_CHANGED_PARAM => user_changed_param(in_data, out_data, params, extra),
            PF_Cmd_RENDER => render_frame(in_data, params, output),
            _ => PF_Err_NONE,
        }
    })
    .unwrap_or(PF_Err_NONE)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sub_seq_data_flatten_unflatten_roundtrip() {
        let orig = SubSeqData {
            external_sub_path: r"C:\Users\Test\Videos\Episode 01 (日本語).srt".into(),
        };
        let flat = orig.encode_flat();
        assert_eq!(flat.len(), SUB_SEQ_FLAT_SIZE);
        let decoded = SubSeqData::decode_flat(&flat).expect("valid flat decode");
        assert_eq!(decoded, orig);

        // Empty path roundtrip
        let empty = SubSeqData::default();
        assert_eq!(SubSeqData::decode_flat(&empty.encode_flat()), Some(empty));

        // Corrupt magic or truncated buffer is cleanly rejected
        let mut bad_magic = flat;
        bad_magic[0] = b'X';
        assert_eq!(SubSeqData::decode_flat(&bad_magic), None);
        assert_eq!(SubSeqData::decode_flat(&flat[..8]), None);
    }

    #[test]
    fn sub_seq_data_truncates_oversized_utf8_on_char_boundary() {
        let long_path = "あ".repeat(500); // 1500 UTF-8 bytes > 1024
        let orig = SubSeqData {
            external_sub_path: long_path,
        };
        let flat = orig.encode_flat();
        let decoded = SubSeqData::decode_flat(&flat).expect("valid truncated utf8");
        assert!(decoded.external_sub_path.len() <= MAX_PATH_BYTES);
        assert!(decoded.external_sub_path.len() >= MAX_PATH_BYTES - 3);
    }

    #[test]
    fn sub_effect_about_and_global_setup_match_pipl_with_clean_ascii_ui() {
        let mut in_data: PF_InData = unsafe { std::mem::zeroed() };
        let mut out_data: PF_OutData = unsafe { std::mem::zeroed() };
        in_data.appl_id = crate::pr_host::APPL_ID_AFTER_EFFECTS;

        let err = unsafe {
            ArsSubEffectMain(
                PF_Cmd_GLOBAL_SETUP,
                &mut in_data,
                &mut out_data,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
            )
        };
        assert_eq!(err, PF_Err_NONE);
        assert_eq!(out_data.my_version, SUB_FX_VERSION);
        assert_eq!(out_data.out_flags as u32, SUB_FX_OUT_FLAGS);
        assert_eq!(out_data.out_flags2 as u32, SUB_FX_OUT_FLAGS2);

        let err = unsafe {
            ArsSubEffectMain(
                PF_Cmd_ABOUT,
                &mut in_data,
                &mut out_data,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
            )
        };
        assert_eq!(err, PF_Err_NONE);
        let msg_bytes: Vec<u8> = out_data
            .return_msg
            .iter()
            .take_while(|&&c| c != 0)
            .map(|&c| c as u8)
            .collect();
        let msg = String::from_utf8(msg_bytes).expect("utf8 about msg");
        assert!(msg.contains("Ars Subtitles"));
        assert!(!msg.contains('—') && !msg.contains('–'));
    }
}
