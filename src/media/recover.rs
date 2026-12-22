//! Pure-Rust + FFmpeg all-container corrupted video recovery engine.
//!
//! - Formats with intact headers at the start (MKV, WebM, AVI, FLV, TS, M2TS, MPG,
//!   WMV, OGV, MXF, or MP4/MOV with `moov`) are salvaged directly without needing a
//!   reference clip.
//! - Truncated MP4/MOV/M4V/3GP files missing their `moov` index are rebuilt using a
//!   working reference clip from the same camera, phone, or recorder.
//! - Header-damaged MKV/WebM files are rebuilt by transplanting the reference header
//!   onto the first intact Matroska `Cluster`.
//!
//! Neither input file is ever modified.

use super::MediaError;
use super::aac_parse;
use super::ffmpeg::{ProgressReader, ffmpeg_file_arg};
use super::fs_safe;
use super::install::FfmpegPaths;
use super::process::{ProcessError, run_command_cancelable};
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

const SCAN_BUF_SIZE: usize = 4 * 1024 * 1024;
const COPY_BUF_SIZE: usize = 64 * 1024;
const MAX_MOOV_BYTES: u64 = 128 * 1024 * 1024;
const MAX_SINGLE_NAL: usize = 16 * 1024 * 1024;

/// How much of a broken video a trial rebuild reads, and how many frames of it must play.
const TRIAL_BYTES: u64 = 12 * 1024 * 1024;
const TRIAL_FRAMES: usize = 45;
/// Videos tried from one folder before giving up. The closest in time come first.
const MAX_CANDIDATES: usize = 24;

const MAX_REF_MKV_HEADER: usize = 2 * 1024 * 1024;
const MKV_EBML_MAGIC: [u8; 4] = [0x1A, 0x45, 0xDF, 0xA3];
const MKV_SEGMENT_ID: [u8; 4] = [0x18, 0x53, 0x80, 0x67];
const MKV_TRACKS_ID: [u8; 4] = [0x16, 0x54, 0xAE, 0x6B];
const MKV_CLUSTER_ID: [u8; 4] = [0x1F, 0x43, 0xB6, 0x75];

/// Shown on a file that cannot be rebuilt by itself when its folder has nothing to borrow from.
pub const NEEDS_GOOD_VIDEO: &str = "Needs a good video from the same camera";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecoveryMode {
    DirectSalvage,
    NeedsReferenceMp4,
    NeedsReferenceMkv,
}

#[derive(Clone, Debug)]
pub struct BrokenAssessment {
    pub mode: RecoveryMode,
    pub size_bytes: u64,
    pub format_label: String,
    /// Nothing is cut off and the index is there, so the file is probably fine.
    pub complete: bool,
    /// Its end or its index is missing for sure. Some formats do not tell either way.
    pub cut_off: bool,
}

/// Whether an AVI ends before its own header says it should. A recording that crashed never got
/// its size written.
fn avi_is_cut_off(head: &[u8], file_len: u64) -> bool {
    let size = head.get(4..8).and_then(|b| b.try_into().ok());
    let size = size.map_or(0, u32::from_le_bytes);
    head.starts_with(b"RIFF") && (size == 0 || u64::from(size) > file_len)
}

/// Whether an MP4 still has its index, and whether nothing is cut off at its end.
fn mp4_index(path: &Path, file_len: u64) -> (bool, bool) {
    let Ok(mut file) = File::open(crate::engine::extended_path(path)) else {
        return (false, false);
    };
    let mut found = false;
    let mut offset = 0u64;
    let mut hdr_buf = [0u8; 16];
    for _ in 0..1024 {
        if offset + 8 > file_len {
            break;
        }
        if file.seek(SeekFrom::Start(offset)).is_err() {
            break;
        }
        let to_read = (file_len - offset).min(16) as usize;
        if file.read_exact(&mut hdr_buf[..to_read]).is_err() {
            break;
        }
        let Some((sz, hdr, kind)) = parse_box_header(&hdr_buf[..to_read]) else {
            break;
        };
        let box_len = if sz == 0 {
            file_len.saturating_sub(offset)
        } else {
            sz
        };
        if box_len < hdr || offset.saturating_add(box_len) > file_len {
            break;
        }
        found |= &kind == b"moov" && box_len > hdr;
        offset += box_len;
    }
    (found, found && offset == file_len)
}

/// Whether an MKV or WebM is as long as its header says.
fn mkv_is_whole(head: &[u8], file_len: u64) -> bool {
    let Some(at) = head.windows(4).position(|w| w == MKV_SEGMENT_ID) else {
        return false;
    };
    let Some(&first) = head.get(at + 4) else {
        return false;
    };
    let extra = first.leading_zeros() as usize;
    let Some(rest) = head.get(at + 5..at + 5 + extra).filter(|_| extra < 8) else {
        return false;
    };
    let mask = 0x7Fu8.checked_shr(extra as u32).unwrap_or(0);
    let unknown = first & mask == mask && rest.iter().all(|&b| b == 0xFF);
    let size = rest
        .iter()
        .fold(u64::from(first & mask), |n, &b| (n << 8) | u64::from(b));
    !unknown && (at as u64 + 5 + extra as u64).saturating_add(size) <= file_len
}

/// Fast (<2 ms) pure-Rust check to classify what a broken video needs without spawning FFmpeg.
pub fn inspect_broken(path: &Path) -> BrokenAssessment {
    let size_bytes = fs::symlink_metadata(crate::engine::extended_path(path))
        .map(|m| m.len())
        .unwrap_or(0);
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    let format_label = if ext.is_empty() {
        "VIDEO".to_owned()
    } else {
        ext.to_ascii_uppercase()
    };

    let mut head = Vec::new();
    if let Ok(mut file) = File::open(crate::engine::extended_path(path)) {
        let to_read = size_bytes.min(64 * 1024) as usize;
        head.resize(to_read, 0);
        if let Ok(n) = file.read(&mut head) {
            head.truncate(n);
        } else {
            head.clear();
        }
    }

    let looks_isobmff = matches!(ext.as_str(), "mp4" | "mov" | "m4v" | "3gp")
        || (head.len() >= 8 && &head[4..8] == b"ftyp");
    if looks_isobmff {
        let (has_index, complete) = mp4_index(path, size_bytes);
        let mode = if has_index {
            RecoveryMode::DirectSalvage
        } else {
            RecoveryMode::NeedsReferenceMp4
        };
        return BrokenAssessment {
            mode,
            size_bytes,
            format_label,
            complete,
            cut_off: !complete,
        };
    }

    let looks_mkv = matches!(ext.as_str(), "mkv" | "webm") || head.starts_with(&MKV_EBML_MAGIC);
    if looks_mkv {
        let has_ebml = head.starts_with(&MKV_EBML_MAGIC);
        let has_tracks = head.windows(4).any(|w| w == MKV_TRACKS_ID);
        let mode = if has_ebml && has_tracks {
            RecoveryMode::DirectSalvage
        } else {
            RecoveryMode::NeedsReferenceMkv
        };
        let complete = mode == RecoveryMode::DirectSalvage && mkv_is_whole(&head, size_bytes);
        return BrokenAssessment {
            mode,
            size_bytes,
            format_label,
            complete,
            cut_off: !complete,
        };
    }

    BrokenAssessment {
        mode: RecoveryMode::DirectSalvage,
        size_bytes,
        format_label,
        complete: false,
        cut_off: avi_is_cut_off(&head, size_bytes),
    }
}

#[derive(Clone, Debug)]
pub struct RecoverOutcome {
    pub output_path: PathBuf,
    #[allow(dead_code)]
    pub video_frames: usize,
    #[allow(dead_code)]
    pub audio_frames: usize,
    pub duration_secs: Option<f64>,
    /// The good video has sound, but none could be found in the broken one.
    pub sound_lost: bool,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct AudioSpecificConfig {
    pub object_type: u8,
    pub sample_rate_idx: u8,
    pub channel_config: u8,
}

#[derive(Clone, Copy, Debug)]
enum VideoCodec {
    H264 {
        nal_len_size: usize,
        max_sample: usize,
    },
    H265 {
        nal_len_size: usize,
        max_sample: usize,
    },
}

#[derive(Clone, Copy, Debug)]
enum AudioCodec {
    AacLc {
        sr_idx: u8,
        ch_cfg: u8,
        max_sample: usize,
    },
    Ac3 {
        max_sample: usize,
    },
    FixedPcm {
        sample_size: usize,
    },
}

/// A piece of sound or camera data that looks like nothing in particular. Only its size, which
/// is the same in every video of that camera, tells where it ends.
#[derive(Clone, Copy, Debug, PartialEq)]
struct KnownChunk {
    size: usize,
    sound: bool,
}

/// More sizes than this in one track mean that they follow no pattern.
const MAX_CHUNK_SIZES: usize = 24;

struct TrackTemplate {
    tkhd_raw: Vec<u8>,
    mdhd_raw: Vec<u8>,
    mdhd_timescale: u32,
    hdlr_raw: Vec<u8>,
    media_header_raw: Vec<u8>,
    dinf_raw: Vec<u8>,
    stsd_raw: Vec<u8>,
    sample_delta: u32,
    /// Bytes per sample of uncompressed sound, which is kept in whole chunks.
    pcm_frame: Option<u32>,
}

impl TrackTemplate {
    fn sample_count(&self, entries: &[SampleEntry]) -> u32 {
        match self.pcm_frame {
            Some(frame) => entries.iter().map(|e| e.size / frame).sum(),
            None => entries.len() as u32,
        }
    }
}

struct RefInfo {
    ftyp_raw: Vec<u8>,
    mvhd_raw: Vec<u8>,
    mvhd_timescale: u32,
    video: Option<(TrackTemplate, VideoCodec)>,
    audio: Option<(TrackTemplate, AudioCodec)>,
    has_sound: bool,
    known: Vec<KnownChunk>,
    /// Its sound is of an unknown kind with pieces of any size, so nothing says what follows a
    /// frame.
    loose: bool,
    ext: String,
}

#[derive(Clone, Copy)]
struct SampleEntry {
    offset: u64,
    size: u32,
    is_keyframe: bool,
}

struct TempFileGuard {
    path: PathBuf,
    armed: bool,
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = fs::remove_file(crate::engine::extended_path(&self.path));
        }
    }
}

fn parse_box_header(data: &[u8]) -> Option<(u64, u64, [u8; 4])> {
    if data.len() < 8 {
        return None;
    }
    let sz32 = u32::from_be_bytes(data[0..4].try_into().ok()?);
    let kind: [u8; 4] = data[4..8].try_into().ok()?;
    if sz32 == 1 {
        if data.len() < 16 {
            return None;
        }
        let sz64 = u64::from_be_bytes(data[8..16].try_into().ok()?);
        Some((sz64, 16, kind))
    } else {
        Some((u64::from(sz32), 8, kind))
    }
}

fn iter_boxes(data: &[u8]) -> impl Iterator<Item = ([u8; 4], &[u8], &[u8])> {
    let mut pos = 0usize;
    std::iter::from_fn(move || {
        if pos + 8 > data.len() {
            return None;
        }
        let (sz, hdr, kind) = parse_box_header(&data[pos..])?;
        let total = if sz == 0 {
            data.len() - pos
        } else {
            usize::try_from(sz).ok()?
        };
        if total < hdr as usize || pos.checked_add(total)? > data.len() {
            return None;
        }
        let raw = &data[pos..pos + total];
        let payload = &data[pos + hdr as usize..pos + total];
        pos += total;
        Some((kind, raw, payload))
    })
}

fn find_child<'a>(payload: &'a [u8], target: &[u8; 4]) -> Option<(&'a [u8], &'a [u8])> {
    for (kind, raw, body) in iter_boxes(payload) {
        if &kind == target {
            return Some((raw, body));
        }
    }
    None
}

fn read_descr_len(data: &[u8], pos: &mut usize) -> Option<usize> {
    let mut len = 0usize;
    for _ in 0..4 {
        let b = *data.get(*pos)?;
        *pos += 1;
        len = (len << 7) | usize::from(b & 0x7F);
        if (b & 0x80) == 0 {
            return Some(len);
        }
    }
    None
}

pub(super) fn parse_esds_asc(data: &[u8]) -> Option<AudioSpecificConfig> {
    // esds FullBox payload: version(1) + flags(3) + descriptors
    let mut pos = 4usize;
    if data.len() <= pos {
        return None;
    }
    while pos < data.len() {
        let tag = data[pos];
        pos += 1;
        let len = read_descr_len(data, &mut pos)?;
        let end = pos.checked_add(len)?.min(data.len());
        match tag {
            0x03 => {
                // ES_Descriptor: ES_ID(2) + flags(1)
                if pos + 3 > end {
                    return None;
                }
                let flags = data[pos + 2];
                pos += 3;
                if (flags & 0x80) != 0 {
                    pos = pos.checked_add(2)?;
                }
                if (flags & 0x40) != 0 {
                    let url_len = usize::from(*data.get(pos)?);
                    pos = pos.checked_add(1 + url_len)?;
                }
                if (flags & 0x20) != 0 {
                    pos = pos.checked_add(2)?;
                }
                if pos > end {
                    return None;
                }
            }
            0x04 => {
                // DecoderConfigDescriptor: 13-byte fixed header before DecoderSpecificInfo.
                if pos + 13 > end {
                    return None;
                }
                pos += 13;
            }
            0x05 => {
                // DecoderSpecificInfo: AudioSpecificConfig
                if pos + 2 > end {
                    return None;
                }
                let b0 = data[pos];
                let b1 = data[pos + 1];
                let mut obj = b0 >> 3;
                let (sr_idx, ch_cfg) = if obj == 31 {
                    if pos + 3 > end {
                        return None;
                    }
                    let b2 = data[pos + 2];
                    obj = 32 + (((b0 & 0x07) << 3) | (b1 >> 5));
                    let sr = (b1 >> 1) & 0x0F;
                    let ch = ((b1 & 0x01) << 3) | (b2 >> 5);
                    (sr, ch)
                } else {
                    (((b0 & 0x07) << 1) | (b1 >> 7), (b1 >> 3) & 0x0F)
                };
                return Some(AudioSpecificConfig {
                    object_type: obj,
                    sample_rate_idx: sr_idx,
                    channel_config: ch_cfg,
                });
            }
            _ => {
                pos = end;
            }
        }
    }
    None
}

fn parse_mvhd_timescale(body: &[u8]) -> Option<u32> {
    let ver = *body.first()?;
    if ver == 0 && body.len() >= 16 {
        Some(u32::from_be_bytes(body[12..16].try_into().ok()?))
    } else if ver == 1 && body.len() >= 24 {
        Some(u32::from_be_bytes(body[20..24].try_into().ok()?))
    } else {
        None
    }
}

fn parse_stts_delta(body: &[u8]) -> Option<u32> {
    if body.len() < 16 {
        return None;
    }
    let count = u32::from_be_bytes(body[4..8].try_into().ok()?) as usize;
    let mut best_count = 0u32;
    let mut best_delta = 0u32;
    for i in 0..count.min(256) {
        let off = 8 + i * 8;
        if off + 8 > body.len() {
            break;
        }
        let sc = u32::from_be_bytes(body[off..off + 4].try_into().ok()?);
        let sd = u32::from_be_bytes(body[off + 4..off + 8].try_into().ok()?);
        if sd > 0 && sc >= best_count {
            best_count = sc;
            best_delta = sd;
        }
    }
    (best_delta > 0).then_some(best_delta)
}

fn parse_stsz_stats(body: &[u8]) -> (u32, usize) {
    let Some(fixed_b) = body.get(4..8).and_then(|s| s.try_into().ok()) else {
        return (0, 0);
    };
    let fixed = u32::from_be_bytes(fixed_b);
    if fixed > 0 {
        return (fixed, fixed as usize);
    }
    let Some(count_b) = body.get(8..12).and_then(|s| s.try_into().ok()) else {
        return (0, 0);
    };
    let max_entries = (body.len() - 12) / 4;
    let count = (u32::from_be_bytes(count_b) as usize).min(max_entries);
    let mut max_sz = 0usize;
    for i in 0..count {
        let off = 12 + i * 4;
        if let Some(sb) = body.get(off..off + 4).and_then(|s| s.try_into().ok()) {
            let s = u32::from_be_bytes(sb) as usize;
            if s > max_sz {
                max_sz = s;
            }
        }
    }
    (0, max_sz)
}

/// The sizes in bytes of the chunks of a track, the most common ones first. Empty when they
/// follow no pattern.
fn chunk_sizes(stbl: &[u8], sample_size: Option<usize>) -> Vec<usize> {
    let child = |kind: &[u8; 4]| find_child(stbl, kind).map_or(&[][..], |(_, body)| body);
    let number = |body: &[u8], at: usize| -> usize {
        let bytes = body.get(at..at + 4).and_then(|b| b.try_into().ok());
        bytes.map_or(0, |b| u32::from_be_bytes(b) as usize)
    };
    let (stsc, stsz) = (child(b"stsc"), child(b"stsz"));
    let chunks = number(child(b"stco"), 4).max(number(child(b"co64"), 4));
    let sample_size = sample_size.or(Some(number(stsz, 4)).filter(|n| *n > 0));
    let runs = number(stsc, 4).min(stsc.len().saturating_sub(8) / 12);
    let samples = number(stsz, 8).min(stsz.len().saturating_sub(12) / 4);
    let mut sizes: Vec<(usize, usize)> = Vec::new();
    let mut sample = 0;
    for run in 0..runs {
        let at = 8 + run * 12;
        let (first, each) = (number(stsc, at), number(stsc, at + 4));
        let next = if run + 1 < runs {
            number(stsc, at + 12)
        } else {
            chunks + 1
        };
        let mut left = next.saturating_sub(first);
        while left > 0 {
            let (size, count) = if let Some(size) = sample_size {
                (each.saturating_mul(size), left)
            } else if sample + each <= samples {
                let size = (sample..sample + each)
                    .map(|i| number(stsz, 12 + i * 4))
                    .sum();
                sample += each;
                (size, 1)
            } else {
                break;
            };
            left -= count;
            match sizes.iter().position(|(known, _)| *known == size) {
                Some(at) => sizes[at].1 += count,
                None if size == 0 => {}
                None if sizes.len() == MAX_CHUNK_SIZES => return Vec::new(),
                None => sizes.push((size, count)),
            }
            if each == 0 {
                break;
            }
        }
    }
    sizes.retain(|(size, _)| *size <= MAX_SINGLE_NAL);
    sizes.sort_by_key(|(_, seen)| std::cmp::Reverse(*seen));
    sizes.into_iter().map(|(size, _)| size).collect()
}

fn parse_video_codec(stsd_body: &[u8], max_sample: usize) -> Option<VideoCodec> {
    if stsd_body.len() < 16 {
        return None;
    }
    for (kind, _raw, body) in iter_boxes(&stsd_body[8..]) {
        // VisualSampleEntry fixed header is 78 bytes after box header.
        if body.len() < 78 {
            continue;
        }
        let sub = &body[78..];
        match &kind {
            b"avc1" | b"avc3" => {
                if let Some((_raw, avcc)) = find_child(sub, b"avcC")
                    && avcc.len() >= 5
                {
                    let nal_len_size = usize::from((avcc[4] & 0x03) + 1);
                    let max_s = max_sample
                        .saturating_mul(3)
                        .clamp(1_000_000, MAX_SINGLE_NAL);
                    return Some(VideoCodec::H264 {
                        nal_len_size,
                        max_sample: max_s,
                    });
                }
            }
            b"hvc1" | b"hev1" => {
                if let Some((_raw, hvcc)) = find_child(sub, b"hvcC")
                    && hvcc.len() >= 22
                {
                    let nal_len_size = usize::from((hvcc[21] & 0x03) + 1);
                    let max_s = max_sample
                        .saturating_mul(3)
                        .clamp(1_000_000, MAX_SINGLE_NAL);
                    return Some(VideoCodec::H265 {
                        nal_len_size,
                        max_sample: max_s,
                    });
                }
            }
            _ => {}
        }
    }
    None
}

fn find_esds_recursive(data: &[u8]) -> Option<&[u8]> {
    for (kind, _raw, body) in iter_boxes(data) {
        if &kind == b"esds" {
            return Some(body);
        }
        if &kind == b"wave"
            && let Some(found) = find_esds_recursive(body)
        {
            return Some(found);
        }
    }
    None
}

fn parse_audio_codec(stsd_body: &[u8], fixed_sz: u32, max_sample: usize) -> Option<AudioCodec> {
    if stsd_body.len() < 16 {
        return None;
    }
    for (kind, _raw, body) in iter_boxes(&stsd_body[8..]) {
        // AudioSampleEntry v0 header is 28 bytes after box header; v1 adds 16, v2 adds 36.
        if body.len() < 28 {
            continue;
        }
        let version = u16::from_be_bytes(body[8..10].try_into().ok()?);
        let hdr_len = match version {
            0 => 28usize,
            1 => 44usize,
            2 => 64usize,
            _ => 28usize,
        };
        if body.len() < hdr_len {
            continue;
        }
        let sub = &body[hdr_len..];
        match &kind {
            b"mp4a" => {
                if let Some(esds) = find_esds_recursive(sub)
                    && let Some(asc) = parse_esds_asc(esds)
                    && matches!(asc.object_type, 2 | 5 | 29)
                {
                    let max_s = max_sample.saturating_mul(2).clamp(4096, 16384);
                    return Some(AudioCodec::AacLc {
                        sr_idx: asc.sample_rate_idx,
                        ch_cfg: asc.channel_config,
                        max_sample: max_s,
                    });
                }
            }
            b"ac-3" | b"ec-3" => {
                let max_s = max_sample.max(4096);
                return Some(AudioCodec::Ac3 { max_sample: max_s });
            }
            b"sowt" | b"twos" | b"lpcm" | b"fl32" | b"fl64" | b"in24" | b"in32" | b"raw "
            | b"ipcm" | b"fpcm" | b"alaw" | b"ulaw"
                if fixed_sz > 0 =>
            {
                // Older QuickTime files say 1 here and mean one sample of every channel.
                let channels = usize::from(u16::from_be_bytes(body[16..18].try_into().ok()?));
                let bits = usize::from(u16::from_be_bytes(body[18..20].try_into().ok()?));
                let bits = if matches!(&kind, b"alaw" | b"ulaw") {
                    8
                } else {
                    bits
                };
                let sample_size = if fixed_sz == 1 {
                    (channels * bits / 8).max(1)
                } else {
                    fixed_sz as usize
                };
                return Some(AudioCodec::FixedPcm { sample_size });
            }
            _ => {}
        }
    }
    None
}

fn parse_reference(path: &Path) -> Result<RefInfo, String> {
    let mut file = File::open(crate::engine::extended_path(path))
        .map_err(|e| format!("Could not open reference video: {e}"))?;
    let file_len = file.metadata().map_err(|e| e.to_string())?.len();
    let mut offset = 0u64;
    let mut ftyp_raw = None;
    let mut moov_bytes = None;
    let mut hdr_buf = [0u8; 16];

    for _ in 0..4096 {
        if offset + 8 > file_len {
            break;
        }
        file.seek(SeekFrom::Start(offset))
            .map_err(|e| e.to_string())?;
        let to_read = (file_len - offset).min(16) as usize;
        file.read_exact(&mut hdr_buf[..to_read])
            .map_err(|e| e.to_string())?;
        let (sz, hdr, kind) = parse_box_header(&hdr_buf[..to_read])
            .ok_or("Invalid box header in reference video.")?;
        let box_len = if sz == 0 {
            file_len.saturating_sub(offset)
        } else {
            sz
        };
        if box_len < hdr || offset.saturating_add(box_len) > file_len {
            break;
        }
        if &kind == b"ftyp" && box_len <= 4096 {
            let mut buf = vec![0u8; box_len as usize];
            file.seek(SeekFrom::Start(offset))
                .map_err(|e| e.to_string())?;
            file.read_exact(&mut buf).map_err(|e| e.to_string())?;
            ftyp_raw = Some(buf);
        } else if &kind == b"moov" {
            let payload_len = box_len - hdr;
            if payload_len > MAX_MOOV_BYTES {
                return Err("Reference video index is too large to read.".into());
            }
            let mut buf = vec![0u8; payload_len as usize];
            file.seek(SeekFrom::Start(offset + hdr))
                .map_err(|e| e.to_string())?;
            file.read_exact(&mut buf).map_err(|e| e.to_string())?;
            moov_bytes = Some(buf);
        }
        offset += box_len;
        if ftyp_raw.is_some() && moov_bytes.is_some() {
            break;
        }
    }

    let ftyp_raw =
        ftyp_raw.unwrap_or_else(|| make_box(b"ftyp", b"isom\x00\x00\x02\x00isomiso2avc1mp41"));
    let moov =
        moov_bytes.ok_or("Reference video is missing its index (is it a working MP4/MOV?)")?;
    let (mvhd_raw, mvhd_body) =
        find_child(&moov, b"mvhd").ok_or("Reference video is missing mvhd metadata.")?;
    let mvhd_timescale = parse_mvhd_timescale(mvhd_body).unwrap_or(1000).max(1);

    let mut video = None;
    let mut audio = None;
    let mut has_sound = false;
    let mut known: Vec<KnownChunk> = Vec::new();
    let mut loose = false;

    for (kind, _raw, trak_body) in iter_boxes(&moov) {
        if &kind != b"trak" {
            continue;
        }
        let Some((tkhd_raw, _)) = find_child(trak_body, b"tkhd") else {
            continue;
        };
        let Some((_, mdia)) = find_child(trak_body, b"mdia") else {
            continue;
        };
        let Some((mdhd_raw, mdhd_body)) = find_child(mdia, b"mdhd") else {
            continue;
        };
        let Some(mdhd_timescale) = parse_mvhd_timescale(mdhd_body).filter(|&t| t > 0) else {
            continue;
        };
        let Some((hdlr_raw, hdlr_body)) = find_child(mdia, b"hdlr") else {
            continue;
        };
        if hdlr_body.len() < 12 {
            continue;
        }
        let handler: [u8; 4] = hdlr_body[8..12].try_into().unwrap();
        has_sound |= &handler == b"soun";
        let Some((_, minf)) = find_child(mdia, b"minf") else {
            continue;
        };
        if !matches!(&handler, b"vide" | b"soun")
            && let Some((_, stbl)) = find_child(minf, b"stbl")
        {
            let sizes = chunk_sizes(stbl, None).into_iter();
            known.extend(sizes.map(|size| KnownChunk { size, sound: false }));
        }
        let media_header_raw = find_child(minf, b"vmhd")
            .or_else(|| find_child(minf, b"smhd"))
            .map(|(r, _)| r.to_vec());
        let Some(media_header_raw) = media_header_raw else {
            continue;
        };
        let Some((dinf_raw, _)) = find_child(minf, b"dinf") else {
            continue;
        };
        let Some((_, stbl)) = find_child(minf, b"stbl") else {
            continue;
        };
        let Some((stsd_raw, stsd_body)) = find_child(stbl, b"stsd") else {
            continue;
        };
        let sample_delta = find_child(stbl, b"stts")
            .and_then(|(_, b)| parse_stts_delta(b))
            .unwrap_or(1024);
        let (fixed_sz, max_sample) = find_child(stbl, b"stsz")
            .map(|(_, b)| parse_stsz_stats(b))
            .unwrap_or((0, 0));

        let mut tmpl = TrackTemplate {
            tkhd_raw: tkhd_raw.to_vec(),
            mdhd_raw: mdhd_raw.to_vec(),
            mdhd_timescale,
            hdlr_raw: hdlr_raw.to_vec(),
            media_header_raw,
            dinf_raw: dinf_raw.to_vec(),
            stsd_raw: stsd_raw.to_vec(),
            sample_delta,
            pcm_frame: None,
        };

        if &handler == b"vide" && video.is_none() {
            if let Some(vc) = parse_video_codec(stsd_body, max_sample) {
                video = Some((tmpl, vc));
            }
        } else if &handler == b"soun" && audio.is_none() {
            let Some(ac) = parse_audio_codec(stsd_body, fixed_sz, max_sample) else {
                // It cannot be rebuilt, but it can still be stepped over.
                let sizes = chunk_sizes(stbl, None);
                loose |= sizes.is_empty();
                known.extend(
                    sizes
                        .into_iter()
                        .map(|size| KnownChunk { size, sound: false }),
                );
                continue;
            };
            if let AudioCodec::FixedPcm { sample_size } = ac {
                tmpl.pcm_frame = u32::try_from(sample_size).ok();
                let sizes = chunk_sizes(stbl, Some(sample_size)).into_iter();
                let sizes = sizes.map(|size| KnownChunk { size, sound: true });
                known.splice(0..0, sizes);
            }
            audio = Some((tmpl, ac));
        }
    }

    if video.is_none() {
        return Err(
            "Reference video does not contain a supported H.264 or H.265 video track.".into(),
        );
    }

    let audio_is_unknown = audio.is_none();
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .filter(|s| matches!(s.as_str(), "mp4" | "mov" | "m4v"))
        .unwrap_or_else(|| "mp4".into());

    Ok(RefInfo {
        ftyp_raw,
        mvhd_raw: mvhd_raw.to_vec(),
        mvhd_timescale,
        video,
        audio,
        has_sound,
        loose: loose && audio_is_unknown,
        known,
        ext,
    })
}

fn find_mdat_range(file: &mut File, file_len: u64) -> Option<(u64, u64)> {
    let mut offset = 0u64;
    let mut hdr_buf = [0u8; 16];
    let mut first_end_after_ftyp = None;

    for _ in 0..1024 {
        if offset + 8 > file_len {
            break;
        }
        file.seek(SeekFrom::Start(offset)).ok()?;
        let to_read = (file_len - offset).min(16) as usize;
        file.read_exact(&mut hdr_buf[..to_read]).ok()?;
        let (sz, hdr, kind) = parse_box_header(&hdr_buf[..to_read])?;
        if &kind == b"mdat" {
            let payload_start = offset + hdr;
            let payload_end = if sz == 0 || sz < hdr || offset.saturating_add(sz) > file_len {
                file_len
            } else {
                offset + sz
            };
            if payload_start < payload_end {
                return Some((payload_start, payload_end));
            }
            return None;
        }
        if &kind == b"ftyp" && sz >= hdr {
            first_end_after_ftyp = Some(offset + sz);
        }
        if sz < hdr || offset.saturating_add(sz) > file_len {
            break;
        }
        offset += sz;
    }

    // Fallback: search first 64 KB for literal "mdat" marker.
    let probe_len = file_len.min(64 * 1024) as usize;
    let mut head = vec![0u8; probe_len];
    file.seek(SeekFrom::Start(0)).ok()?;
    file.read_exact(&mut head).ok()?;
    if let Some(pos) = head.windows(4).position(|w| w == b"mdat") {
        let start = if pos >= 4 && u32::from_be_bytes(head[pos - 4..pos].try_into().unwrap()) == 1 {
            (pos + 12) as u64
        } else {
            (pos + 4) as u64
        };
        if start < file_len {
            return Some((start, file_len));
        }
    }
    first_end_after_ftyp
        .filter(|&s| s < file_len)
        .map(|s| (s, file_len))
}

struct ExpGolomb<'a> {
    data: &'a [u8],
    bit_pos: usize,
}

impl<'a> ExpGolomb<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, bit_pos: 0 }
    }

    fn read_bit(&mut self) -> Option<u8> {
        let byte_idx = self.bit_pos >> 3;
        if byte_idx >= self.data.len() {
            return None;
        }
        let b = (self.data[byte_idx] >> (7 - (self.bit_pos & 7))) & 1;
        self.bit_pos += 1;
        Some(b)
    }

    fn read_ue(&mut self) -> Option<u32> {
        let mut zeros = 0usize;
        while self.read_bit()? == 0 {
            zeros += 1;
            if zeros > 16 {
                return None;
            }
        }
        let mut val = 1u32;
        for _ in 0..zeros {
            val = (val << 1) | u32::from(self.read_bit()?);
        }
        Some(val - 1)
    }
}

fn read_be_len(data: &[u8], n: usize) -> Option<usize> {
    if data.len() < n {
        return None;
    }
    let mut v = 0usize;
    for &b in &data[..n] {
        v = (v << 8) | usize::from(b);
    }
    Some(v)
}

fn h264_nal_info(data: &[u8], nal_len_size: usize, max_nal: usize) -> Option<(usize, u8, bool)> {
    let nlen = read_be_len(data, nal_len_size)?;
    if nlen == 0 || nlen > max_nal || data.len() < nal_len_size + nlen {
        return None;
    }
    let hdr = data[nal_len_size];
    if (hdr & 0x80) != 0 {
        return None;
    }
    let ref_idc = (hdr >> 5) & 0x03;
    let nal_type = hdr & 0x1F;
    let valid = match nal_type {
        // Non-IDR slice
        1 => nlen >= 4,
        // IDR slice (must have ref_idc != 0)
        5 => ref_idc != 0 && nlen >= 4,
        // SEI / AUD / Filler (ref_idc == 0)
        6 | 9 | 12 => ref_idc == 0 && nlen >= 1,
        // SPS / PPS (must have ref_idc != 0)
        7 | 8 => ref_idc != 0 && (2..=4096).contains(&nlen),
        _ => false,
    };
    if !valid {
        return None;
    }
    let is_first_slice = if nal_type == 1 || nal_type == 5 {
        let mut eg = ExpGolomb::new(&data[nal_len_size + 1..nal_len_size + nlen]);
        let first_mb = eg.read_ue()?;
        let slice_type = eg.read_ue()?;
        if first_mb > 32_768 || slice_type > 9 {
            return None;
        }
        first_mb == 0
    } else {
        false
    };
    Some((nal_len_size + nlen, nal_type, is_first_slice))
}

fn match_h264_au(data: &[u8], nal_len_size: usize, max_sample: usize) -> Option<(usize, bool)> {
    let (first_total, first_type, first_slice_start) =
        h264_nal_info(data, nal_len_size, max_sample)?;
    // An access unit must start at AUD/SPS/PPS/SEI or a slice with first_mb_in_slice == 0.
    let starts_au = matches!(first_type, 6..=9) || first_slice_start;
    if !starts_au {
        return None;
    }
    let mut pos = first_total;
    let mut has_vcl = matches!(first_type, 1 | 5);
    let mut is_key = first_type == 5;

    while pos < data.len() && pos < max_sample {
        let Some((ntotal, ntype, is_first)) = h264_nal_info(&data[pos..], nal_len_size, max_sample)
        else {
            break;
        };
        if pos + ntotal > max_sample {
            break;
        }
        if has_vcl && (matches!(ntype, 6..=9) || is_first) {
            break;
        }
        if matches!(ntype, 1 | 5) {
            has_vcl = true;
            if ntype == 5 {
                is_key = true;
            }
        }
        pos += ntotal;
    }

    has_vcl.then_some((pos, is_key))
}

fn h265_nal_info(data: &[u8], nal_len_size: usize, max_nal: usize) -> Option<(usize, u8, bool)> {
    let nlen = read_be_len(data, nal_len_size)?;
    if nlen < 2 || nlen > max_nal || data.len() < nal_len_size + nlen {
        return None;
    }
    let h0 = data[nal_len_size];
    let h1 = data[nal_len_size + 1];
    if (h0 & 0x80) != 0 {
        return None;
    }
    let nal_type = (h0 >> 1) & 0x3F;
    let layer_id = ((h0 & 0x01) << 5) | (h1 >> 3);
    let tid = h1 & 0x07;
    if layer_id != 0 || tid == 0 {
        return None;
    }
    let is_vcl = nal_type <= 21;
    let is_meta = matches!(nal_type, 32 | 33 | 34 | 35 | 38 | 39 | 40);
    if !is_vcl && !is_meta {
        return None;
    }
    let is_first_slice = if is_vcl {
        nlen >= 4 && (data[nal_len_size + 2] & 0x80) != 0
    } else {
        false
    };
    Some((nal_len_size + nlen, nal_type, is_first_slice))
}

fn match_h265_au(data: &[u8], nal_len_size: usize, max_sample: usize) -> Option<(usize, bool)> {
    let (first_total, first_type, first_slice_start) =
        h265_nal_info(data, nal_len_size, max_sample)?;
    let starts_au = matches!(first_type, 32 | 33 | 34 | 35 | 39) || first_slice_start;
    if !starts_au {
        return None;
    }
    let mut pos = first_total;
    let mut has_vcl = first_type <= 21;
    let mut is_key = (16..=21).contains(&first_type);

    while pos < data.len() && pos < max_sample {
        let Some((ntotal, ntype, is_first)) = h265_nal_info(&data[pos..], nal_len_size, max_sample)
        else {
            break;
        };
        if pos + ntotal > max_sample {
            break;
        }
        if has_vcl && (matches!(ntype, 32 | 33 | 34 | 35 | 39) || is_first) {
            break;
        }
        if ntype <= 21 {
            has_vcl = true;
            if (16..=21).contains(&ntype) {
                is_key = true;
            }
        }
        pos += ntotal;
    }

    has_vcl.then_some((pos, is_key))
}

const AC3_FRAME_SIZES: [[u16; 3]; 38] = [
    [64, 69, 96],
    [64, 70, 96],
    [80, 87, 120],
    [80, 88, 120],
    [96, 104, 144],
    [96, 105, 144],
    [112, 121, 168],
    [112, 122, 168],
    [128, 139, 192],
    [128, 140, 192],
    [160, 174, 240],
    [160, 175, 240],
    [192, 208, 288],
    [192, 209, 288],
    [224, 243, 336],
    [224, 244, 336],
    [256, 278, 384],
    [256, 279, 384],
    [320, 348, 480],
    [320, 349, 480],
    [384, 417, 576],
    [384, 418, 576],
    [448, 487, 672],
    [448, 488, 672],
    [512, 557, 768],
    [512, 558, 768],
    [640, 696, 960],
    [640, 697, 960],
    [768, 835, 1152],
    [768, 836, 1152],
    [896, 975, 1344],
    [896, 976, 1344],
    [1024, 1114, 1536],
    [1024, 1115, 1536],
    [1152, 1253, 1728],
    [1152, 1254, 1728],
    [1280, 1393, 1920],
    [1280, 1394, 1920],
];

fn match_ac3_frame(data: &[u8]) -> Option<usize> {
    if data.len() < 6 || data[0] != 0x0B || data[1] != 0x77 {
        return None;
    }
    // Dolby Digital Plus writes its size as a number. The extra channels of one moment follow as
    // frames of their own and belong to the same sample.
    if (11..=16).contains(&(data[5] >> 3)) {
        let len = (usize::from(data[2] & 7) << 8 | usize::from(data[3])) * 2 + 2;
        let rest = data.get(len..)?;
        let is_extra = rest.len() >= 6 && rest[..2] == [0x0B, 0x77] && rest[2] >> 6 == 1;
        let extra = is_extra.then(|| match_ac3_frame(rest)).flatten();
        return Some(len + extra.unwrap_or(0));
    }
    let fscod = usize::from(data[4] >> 6);
    let frmsizecod = usize::from(data[4] & 0x3F);
    if fscod >= 3 || frmsizecod >= 38 {
        return None;
    }
    let words = usize::from(AC3_FRAME_SIZES[frmsizecod][fscod]);
    let bytes = words * 2;
    (bytes <= data.len()).then_some(bytes)
}

fn match_video(data: &[u8], vc: VideoCodec) -> Option<(usize, bool)> {
    match vc {
        VideoCodec::H264 {
            nal_len_size,
            max_sample,
        } => match_h264_au(data, nal_len_size, max_sample),
        VideoCodec::H265 {
            nal_len_size,
            max_sample,
        } => match_h265_au(data, nal_len_size, max_sample),
    }
}

fn match_audio(data: &[u8], ac: AudioCodec, vc: VideoCodec) -> Option<usize> {
    match ac {
        AudioCodec::AacLc {
            sr_idx,
            ch_cfg,
            max_sample,
        } => {
            let len = aac_parse::parse_aac_lc_frame_len(data, sr_idx, ch_cfg)?;
            if len < 6 || len > max_sample {
                return None;
            }
            // Confirm boundary lands on another valid audio frame, a video AU, or EOF.
            let rem = &data[len..];
            if rem.len() <= 32
                || match_video(rem, vc).is_some()
                || aac_parse::parse_aac_lc_frame_len(rem, sr_idx, ch_cfg).is_some()
            {
                Some(len)
            } else {
                None
            }
        }
        AudioCodec::Ac3 { max_sample } => {
            let len = match_ac3_frame(data)?;
            (len <= max_sample).then_some(len)
        }
        // Any bytes at all can be uncompressed sound. It is found by the size of its chunks.
        AudioCodec::FixedPcm { .. } => None,
    }
}

/// Whether what comes after a frame makes sense: another frame, sound, one or two chunks of a
/// known size and then a frame, or the end of the data.
fn frame_is_followed(
    rest: &[u8],
    vc: VideoCodec,
    ac: Option<AudioCodec>,
    known: &[KnownChunk],
) -> bool {
    rest.len() <= 32
        || match_video(rest, vc).is_some()
        || ac.is_some_and(|ac| match_audio(rest, ac, vc).is_some())
        || chunks_before_frame(rest, vc, known).is_some()
}

/// One or two chunks of a known size that end where a frame starts.
fn chunks_before_frame(
    data: &[u8],
    vc: VideoCodec,
    known: &[KnownChunk],
) -> Option<(KnownChunk, Option<KnownChunk>)> {
    let ends_at_frame = |rest: &[u8]| rest.len() <= 32 || match_video(rest, vc).is_some();
    let after = |chunk: &KnownChunk| data.get(chunk.size..);
    if let Some(one) = known.iter().find(|c| after(c).is_some_and(ends_at_frame)) {
        return Some((*one, None));
    }
    known.iter().find_map(|first| {
        let rest = after(first)?;
        let second = known
            .iter()
            .find(|c| rest.get(c.size..).is_some_and(ends_at_frame))?;
        Some((*first, Some(*second)))
    })
}

#[allow(clippy::too_many_arguments)]
fn scan_mdat(
    file: &mut File,
    mdat_start: u64,
    mdat_end: u64,
    vc: VideoCodec,
    ac: Option<AudioCodec>,
    known: &[KnownChunk],
    loose: bool,
    cancel: &AtomicBool,
    on_progress: &mut dyn FnMut(Option<f32>),
) -> Result<(Vec<SampleEntry>, Vec<SampleEntry>), MediaError> {
    let total_len = mdat_end.saturating_sub(mdat_start).max(1);
    let mut video_samples = Vec::new();
    let mut audio_samples = Vec::new();
    // A frame is only recognised when all of it is in memory, and 4K keyframes can be several
    // megabytes, so always keep room for the largest one ahead of the read position, and for
    // the chunks and the frame after it.
    let max_sample = match vc {
        VideoCodec::H264 { max_sample, .. } | VideoCodec::H265 { max_sample, .. } => max_sample,
    };
    let max_chunk = known.iter().map(|c| c.size).max().unwrap_or(0);
    let lookahead = 2 * max_sample + 2 * max_chunk;
    // True while each piece starts right where the last one ended.
    let mut in_step = true;
    // Any bytes can look like a frame by chance. One that is not followed by something that makes
    // sense waits here, and only counts when the next piece does not start in the middle of it.
    let mut unsure: Option<SampleEntry> = None;
    let settle = |unsure: &mut Option<SampleEntry>, video: &mut Vec<SampleEntry>, next: u64| {
        if let Some(frame) = unsure.take()
            && frame.offset + u64::from(frame.size) <= next
        {
            video.push(frame);
        }
    };
    let mut buf = vec![0u8; SCAN_BUF_SIZE.max(lookahead * 2)];
    let mut buf_start = mdat_start;
    let mut buf_len = 0usize;
    let mut pos = mdat_start;
    let mut last_pct = 999u32;
    let mut iters = 0u64;

    let refill = |file: &mut File, from: u64, buf: &mut [u8]| -> Result<usize, MediaError> {
        let want = (mdat_end.saturating_sub(from) as usize).min(buf.len());
        if want == 0 {
            return Ok(0);
        }
        file.seek(SeekFrom::Start(from))
            .map_err(|e| MediaError::Failed(format!("Read error: {e}")))?;
        let mut got = 0usize;
        while got < want {
            let n = file
                .read(&mut buf[got..want])
                .map_err(|e| MediaError::Failed(format!("Read error: {e}")))?;
            if n == 0 {
                break;
            }
            got += n;
        }
        Ok(got)
    };

    const MAX_SAMPLES: usize = 5_000_000;
    while pos < mdat_end {
        iters += 1;
        if iters.is_multiple_of(256) && cancel.load(Ordering::Relaxed) {
            return Err(MediaError::Canceled);
        }
        if video_samples.len().saturating_add(audio_samples.len()) >= MAX_SAMPLES {
            return Err(MediaError::Failed(
                "Damaged file exceeded the maximum recoverable sample count.".into(),
            ));
        }

        let need_refill = pos < buf_start
            || pos >= buf_start + buf_len as u64
            || ((buf_start + buf_len as u64) < mdat_end
                && buf_start + (buf_len as u64) - pos < lookahead as u64);
        if need_refill {
            buf_start = pos;
            buf_len = refill(file, pos, &mut buf)?;
            if buf_len == 0 {
                break;
            }
        }

        let rel = (pos - buf_start) as usize;
        let slice = &buf[rel..buf_len];

        let pct = (((pos - mdat_start) as f64 / total_len as f64) * 100.0) as u32;
        if pct != last_pct {
            last_pct = pct;
            on_progress(Some((pos - mdat_start) as f32 / total_len as f32));
        }

        let frame = match_video(slice, vc).map(|(len, is_keyframe)| SampleEntry {
            offset: pos,
            size: len as u32,
            is_keyframe,
        });
        if let Some(frame) = frame
            && frame_is_followed(&slice[frame.size as usize..], vc, ac, known)
        {
            settle(&mut unsure, &mut video_samples, pos);
            video_samples.push(frame);
            in_step = true;
            pos += u64::from(frame.size);
            continue;
        }

        if let Some(audio_codec) = ac
            && let Some(a_len) = match_audio(slice, audio_codec, vc)
        {
            settle(&mut unsure, &mut video_samples, pos);
            in_step = true;
            if let Ok(sz) = u32::try_from(a_len) {
                audio_samples.push(SampleEntry {
                    offset: pos,
                    size: sz,
                    is_keyframe: true,
                });
            }
            pos += a_len as u64;
            continue;
        }

        if in_step && let Some((first, second)) = chunks_before_frame(slice, vc, known) {
            for chunk in std::iter::once(first).chain(second) {
                if chunk.sound {
                    audio_samples.push(SampleEntry {
                        offset: pos,
                        size: chunk.size as u32,
                        is_keyframe: true,
                    });
                }
                pos += chunk.size as u64;
            }
            continue;
        }

        if let Some(frame) = frame.filter(|_| in_step || loose) {
            let free = unsure.is_none_or(|u| u.offset + u64::from(u.size) <= pos);
            if free {
                settle(&mut unsure, &mut video_samples, pos);
                unsure = Some(frame);
            }
        }
        in_step = false;
        pos += 1;
    }
    settle(&mut unsure, &mut video_samples, mdat_end);

    Ok((video_samples, audio_samples))
}

fn make_box(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let total = (payload.len() as u32).saturating_add(8);
    let mut out = Vec::with_capacity(total as usize);
    out.extend_from_slice(&total.to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(payload);
    out
}

fn patch_mvhd_duration(raw: &[u8], duration: u64) -> Vec<u8> {
    let mut out = raw.to_vec();
    if out.len() < 12 {
        return out;
    }
    let ver = out[8];
    if ver == 0 && out.len() >= 28 {
        out[24..28].copy_from_slice(&(duration.min(u64::from(u32::MAX)) as u32).to_be_bytes());
    } else if ver == 1 && out.len() >= 40 {
        out[32..40].copy_from_slice(&duration.to_be_bytes());
    }
    out
}

fn patch_tkhd_duration_and_id(raw: &[u8], track_id: u32, duration: u64) -> Vec<u8> {
    let mut out = raw.to_vec();
    if out.len() < 12 {
        return out;
    }
    let ver = out[8];
    if ver == 0 && out.len() >= 32 {
        out[20..24].copy_from_slice(&track_id.to_be_bytes());
        out[28..32].copy_from_slice(&(duration.min(u64::from(u32::MAX)) as u32).to_be_bytes());
    } else if ver == 1 && out.len() >= 44 {
        out[28..32].copy_from_slice(&track_id.to_be_bytes());
        out[36..44].copy_from_slice(&duration.to_be_bytes());
    }
    out
}

fn patch_mdhd_duration(raw: &[u8], duration: u64) -> Vec<u8> {
    let mut out = raw.to_vec();
    if out.len() < 12 {
        return out;
    }
    let ver = out[8];
    if ver == 0 && out.len() >= 28 {
        out[24..28].copy_from_slice(&(duration.min(u64::from(u32::MAX)) as u32).to_be_bytes());
    } else if ver == 1 && out.len() >= 40 {
        out[32..40].copy_from_slice(&duration.to_be_bytes());
    }
    out
}

fn build_trak(
    tmpl: &TrackTemplate,
    track_id: u32,
    samples: &[SampleEntry],
    chunk_offsets: &[u64],
    mvhd_timescale: u32,
    include_stss: bool,
) -> Vec<u8> {
    let sample_count = tmpl.sample_count(samples);
    let mdhd_dur = u64::from(sample_count).saturating_mul(u64::from(tmpl.sample_delta));
    let mvhd_dur = if tmpl.mdhd_timescale > 0 {
        ((mdhd_dur as u128) * u128::from(mvhd_timescale) / u128::from(tmpl.mdhd_timescale))
            .min(u128::from(u64::MAX)) as u64
    } else {
        mdhd_dur
    };

    // stts
    let mut stts_p = Vec::with_capacity(16);
    stts_p.extend_from_slice(&0u32.to_be_bytes());
    stts_p.extend_from_slice(&1u32.to_be_bytes());
    stts_p.extend_from_slice(&sample_count.to_be_bytes());
    stts_p.extend_from_slice(&tmpl.sample_delta.to_be_bytes());
    let stts = make_box(b"stts", &stts_p);

    // stss (video keyframes only)
    let stss = if include_stss {
        let mut keys: Vec<u32> = samples
            .iter()
            .enumerate()
            .filter_map(|(i, s)| s.is_keyframe.then_some(i as u32 + 1))
            .collect();
        if keys.is_empty() && !samples.is_empty() {
            keys.push(1);
        }
        let mut p = Vec::with_capacity(8 + keys.len() * 4);
        p.extend_from_slice(&0u32.to_be_bytes());
        p.extend_from_slice(&(keys.len() as u32).to_be_bytes());
        for k in keys {
            p.extend_from_slice(&k.to_be_bytes());
        }
        Some(make_box(b"stss", &p))
    } else {
        None
    };

    // stsc: 1 sample per chunk for exact random-access reconstruction. Uncompressed sound has
    // many small samples of one size, so there each chunk stays whole.
    let mut runs: Vec<(u32, u32)> = Vec::new();
    match tmpl.pcm_frame {
        None => runs.push((1, 1)),
        Some(frame) => {
            for (i, chunk) in samples.iter().enumerate() {
                let each = chunk.size / frame;
                if runs.last().is_none_or(|(_, last)| *last != each) {
                    runs.push((i as u32 + 1, each));
                }
            }
        }
    }
    let mut stsc_p = Vec::with_capacity(8 + runs.len() * 12);
    stsc_p.extend_from_slice(&0u32.to_be_bytes());
    stsc_p.extend_from_slice(&(runs.len() as u32).to_be_bytes());
    for (first, each) in runs {
        stsc_p.extend_from_slice(&first.to_be_bytes());
        stsc_p.extend_from_slice(&each.to_be_bytes());
        stsc_p.extend_from_slice(&1u32.to_be_bytes());
    }
    let stsc = make_box(b"stsc", &stsc_p);

    // stsz
    let mut stsz_p = Vec::with_capacity(12 + samples.len() * 4);
    stsz_p.extend_from_slice(&0u32.to_be_bytes());
    stsz_p.extend_from_slice(&tmpl.pcm_frame.unwrap_or(0).to_be_bytes());
    stsz_p.extend_from_slice(&sample_count.to_be_bytes());
    if tmpl.pcm_frame.is_none() {
        for s in samples {
            stsz_p.extend_from_slice(&s.size.to_be_bytes());
        }
    }
    let stsz = make_box(b"stsz", &stsz_p);

    // co64
    let mut co64_p = Vec::with_capacity(8 + chunk_offsets.len() * 8);
    co64_p.extend_from_slice(&0u32.to_be_bytes());
    co64_p.extend_from_slice(&(chunk_offsets.len() as u32).to_be_bytes());
    for &off in chunk_offsets {
        co64_p.extend_from_slice(&off.to_be_bytes());
    }
    let co64 = make_box(b"co64", &co64_p);

    let mut stbl_p = Vec::with_capacity(
        tmpl.stsd_raw.len()
            + stts.len()
            + stss.as_ref().map_or(0, Vec::len)
            + stsc.len()
            + stsz.len()
            + co64.len(),
    );
    stbl_p.extend_from_slice(&tmpl.stsd_raw);
    stbl_p.extend_from_slice(&stts);
    if let Some(s) = &stss {
        stbl_p.extend_from_slice(s);
    }
    stbl_p.extend_from_slice(&stsc);
    stbl_p.extend_from_slice(&stsz);
    stbl_p.extend_from_slice(&co64);
    let stbl = make_box(b"stbl", &stbl_p);

    let mut minf_p =
        Vec::with_capacity(tmpl.media_header_raw.len() + tmpl.dinf_raw.len() + stbl.len());
    minf_p.extend_from_slice(&tmpl.media_header_raw);
    minf_p.extend_from_slice(&tmpl.dinf_raw);
    minf_p.extend_from_slice(&stbl);
    let minf = make_box(b"minf", &minf_p);

    let mdhd = patch_mdhd_duration(&tmpl.mdhd_raw, mdhd_dur);
    let mut mdia_p = Vec::with_capacity(mdhd.len() + tmpl.hdlr_raw.len() + minf.len());
    mdia_p.extend_from_slice(&mdhd);
    mdia_p.extend_from_slice(&tmpl.hdlr_raw);
    mdia_p.extend_from_slice(&minf);
    let mdia = make_box(b"mdia", &mdia_p);

    let tkhd = patch_tkhd_duration_and_id(&tmpl.tkhd_raw, track_id, mvhd_dur);
    let mut trak_p = Vec::with_capacity(tkhd.len() + mdia.len());
    trak_p.extend_from_slice(&tkhd);
    trak_p.extend_from_slice(&mdia);
    make_box(b"trak", &trak_p)
}

fn build_moov(
    ref_info: &RefInfo,
    video_samples: &[SampleEntry],
    video_offsets: &[u64],
    audio_samples: &[SampleEntry],
    audio_offsets: &[u64],
) -> (Vec<u8>, Option<f64>) {
    let mut max_dur_mvhd = 0u64;
    let mut traks = Vec::new();
    let mut next_id = 1u32;

    if let Some((vtmpl, _)) = &ref_info.video {
        let mdhd_dur = u64::from(video_samples.len() as u32) * u64::from(vtmpl.sample_delta);
        let d = (mdhd_dur as u128 * u128::from(ref_info.mvhd_timescale)
            / u128::from(vtmpl.mdhd_timescale.max(1))) as u64;
        max_dur_mvhd = max_dur_mvhd.max(d);
        traks.push(build_trak(
            vtmpl,
            next_id,
            video_samples,
            video_offsets,
            ref_info.mvhd_timescale,
            true,
        ));
        next_id += 1;
    }

    if let Some((atmpl, _)) = &ref_info.audio
        && !audio_samples.is_empty()
    {
        let mdhd_dur = u64::from(atmpl.sample_count(audio_samples)) * u64::from(atmpl.sample_delta);
        let d = (mdhd_dur as u128 * u128::from(ref_info.mvhd_timescale)
            / u128::from(atmpl.mdhd_timescale.max(1))) as u64;
        max_dur_mvhd = max_dur_mvhd.max(d);
        traks.push(build_trak(
            atmpl,
            next_id,
            audio_samples,
            audio_offsets,
            ref_info.mvhd_timescale,
            false,
        ));
    }

    let mut mvhd = patch_mvhd_duration(&ref_info.mvhd_raw, max_dur_mvhd);
    // Update next_track_ID to avoid collisions.
    let next_track_id = (traks.len() as u32) + 1;
    if mvhd.len() >= 108 && mvhd[8] == 0 {
        mvhd[104..108].copy_from_slice(&next_track_id.to_be_bytes());
    } else if mvhd.len() >= 120 && mvhd[8] == 1 {
        mvhd[116..120].copy_from_slice(&next_track_id.to_be_bytes());
    }

    let mut moov_p = Vec::with_capacity(mvhd.len() + traks.iter().map(Vec::len).sum::<usize>());
    moov_p.extend_from_slice(&mvhd);
    for t in traks {
        moov_p.extend_from_slice(&t);
    }
    let dur_secs = (max_dur_mvhd > 0 && ref_info.mvhd_timescale > 0)
        .then_some(max_dur_mvhd as f64 / f64::from(ref_info.mvhd_timescale));
    (make_box(b"moov", &moov_p), dur_secs)
}

fn verify_with_ffprobe(ffprobe: &Path, file: &Path, cancel: &AtomicBool) -> bool {
    let mut args = vec![
        OsString::from("-v"),
        OsString::from("error"),
        OsString::from("-show_entries"),
        OsString::from("stream=codec_type"),
        OsString::from("-of"),
        OsString::from("csv=p=0"),
    ];
    super::ffmpeg::push_input_whitelists(&mut args);
    args.push(ffmpeg_file_arg(file));
    let Ok(out) = super::process::run_command_cancelable_ex(
        ffprobe,
        &args,
        cancel,
        Some(std::time::Duration::from_secs(30)),
        None,
        None,
    ) else {
        return false;
    };
    out.success && out.stdout_lines.iter().any(|l| !l.trim().is_empty())
}

/// Writes the found frames into `dest` with the index borrowed from the good video, and returns
/// how long the result is.
fn mux_mp4(
    src: &mut File,
    ref_info: &RefInfo,
    video_samples: &[SampleEntry],
    audio_samples: &[SampleEntry],
    dest: &Path,
    cancel: &AtomicBool,
    on_progress: &mut dyn FnMut(Option<f32>),
) -> Result<Option<f64>, MediaError> {
    let total_payload: u64 = video_samples
        .iter()
        .chain(audio_samples.iter())
        .map(|s| u64::from(s.size))
        .sum();
    let dummy_v = vec![0u64; video_samples.len()];
    let dummy_a = vec![0u64; audio_samples.len()];
    let (dummy_moov, _) = build_moov(ref_info, video_samples, &dummy_v, audio_samples, &dummy_a);

    let mdat_header_size = 16u64;
    let mdat_payload_start =
        ref_info.ftyp_raw.len() as u64 + dummy_moov.len() as u64 + mdat_header_size;

    let mut cur_off = mdat_payload_start;
    let mut v_offsets = Vec::with_capacity(video_samples.len());
    for s in video_samples {
        v_offsets.push(cur_off);
        cur_off += u64::from(s.size);
    }
    let mut a_offsets = Vec::with_capacity(audio_samples.len());
    for s in audio_samples {
        a_offsets.push(cur_off);
        cur_off += u64::from(s.size);
    }

    let (moov, duration_secs) = build_moov(
        ref_info,
        video_samples,
        &v_offsets,
        audio_samples,
        &a_offsets,
    );
    debug_assert_eq!(moov.len(), dummy_moov.len());

    on_progress(Some(0.0));

    {
        let out_file = File::create(crate::engine::extended_path(dest))
            .map_err(|e| MediaError::Failed(format!("Could not create output file: {e}")))?;
        let mut w = BufWriter::with_capacity(COPY_BUF_SIZE, out_file);
        w.write_all(&ref_info.ftyp_raw)
            .map_err(|e| MediaError::Failed(e.to_string()))?;
        w.write_all(&moov)
            .map_err(|e| MediaError::Failed(e.to_string()))?;
        // 64-bit mdat header handles outputs larger than 4 GB cleanly.
        w.write_all(&1u32.to_be_bytes())
            .map_err(|e| MediaError::Failed(e.to_string()))?;
        w.write_all(b"mdat")
            .map_err(|e| MediaError::Failed(e.to_string()))?;
        w.write_all(&(mdat_header_size + total_payload).to_be_bytes())
            .map_err(|e| MediaError::Failed(e.to_string()))?;

        let mut copy_buf = vec![0u8; COPY_BUF_SIZE];
        let mut written = 0u64;
        let total_samples = video_samples.len() + audio_samples.len();
        let mut last_pct = 999u32;

        for (i, s) in video_samples.iter().chain(audio_samples.iter()).enumerate() {
            if i.is_multiple_of(64) && cancel.load(Ordering::Relaxed) {
                return Err(MediaError::Canceled);
            }
            src.seek(SeekFrom::Start(s.offset))
                .map_err(|e| MediaError::Failed(e.to_string()))?;
            let mut rem = s.size as usize;
            while rem > 0 {
                let want = rem.min(copy_buf.len());
                src.read_exact(&mut copy_buf[..want])
                    .map_err(|e| MediaError::Failed(e.to_string()))?;
                w.write_all(&copy_buf[..want])
                    .map_err(|e| MediaError::Failed(e.to_string()))?;
                rem -= want;
                written += want as u64;
            }
            if total_samples > 0 && total_payload > 0 {
                let pct = ((written as f64 / total_payload as f64) * 100.0) as u32;
                if pct != last_pct {
                    last_pct = pct;
                    on_progress(Some(written as f32 / total_payload as f32));
                }
            }
        }
        w.flush()
            .map_err(|e| MediaError::Failed(format!("Could not finish writing output: {e}")))?;
    }

    Ok(duration_secs)
}

/// Cameras and OBS often store frames in another order than they are shown. A rebuilt index only
/// has the stored order, which makes the picture jump back and forth, so FFmpeg works out the
/// right one and writes it into a new file. `None` when there is nothing to put right.
fn restore_frame_order(
    paths: &FfmpegPaths,
    rebuilt: &Path,
    ext: &str,
    duration_secs: Option<f64>,
    cancel: &AtomicBool,
    on_progress: &mut dyn FnMut(Option<f32>),
) -> Result<Option<TempFileGuard>, MediaError> {
    let mut ask: Vec<OsString> = ["-v", "error", "-select_streams", "v:0", "-show_entries"]
        .map(OsString::from)
        .into();
    ask.extend(["stream=has_b_frames", "-of", "csv=p=0"].map(OsString::from));
    super::ffmpeg::push_input_whitelists(&mut ask);
    ask.push(ffmpeg_file_arg(rebuilt));
    let limit = Some(std::time::Duration::from_secs(30));
    let out =
        super::process::run_command_cancelable_ex(&paths.ffprobe, &ask, cancel, limit, None, None);
    let reordered = out.is_ok_and(|out| {
        let count = out.stdout_lines.first().map(|l| l.trim().parse::<u32>());
        count.is_some_and(|n| n.is_ok_and(|n| n > 0))
    });
    let size = fs::metadata(crate::engine::extended_path(rebuilt)).map_or(0, |m| m.len());
    let parent = rebuilt.parent().unwrap_or_else(|| Path::new("."));
    // Without room for a second file the first one is still worth having.
    if !reordered || fs_safe::check_free_space(parent, fs_safe::required_space_for(size)).is_err() {
        return Ok(None);
    }
    let path = fs_safe::create_sibling_temp_path(parent, ext).map_err(MediaError::Failed)?;
    let guard = TempFileGuard { path, armed: true };
    let mut args: Vec<OsString> = ["-nostdin", "-y", "-v", "error", "-progress", "pipe:1"]
        .map(OsString::from)
        .into();
    super::ffmpeg::push_input_whitelists(&mut args);
    args.push(OsString::from("-i"));
    args.push(ffmpeg_file_arg(rebuilt));
    let copy = ["-map", "0", "-c", "copy", "-bsf:v", "dts2pts"];
    args.extend(copy.map(OsString::from));
    args.extend(["-movflags", "+faststart"].map(OsString::from));
    args.push(ffmpeg_file_arg(&guard.path));
    let mut reader = ProgressReader::new("Recovering", None).or_by_size(size);
    let mut cb = |line: &str| {
        if let Some(step) = reader.read(line) {
            on_progress(step.fraction);
        }
    };
    match run_command_cancelable(&paths.ffmpeg, &args, cancel, Some(&mut cb)) {
        Err(ProcessError::Canceled) => Err(MediaError::Canceled),
        Ok(out) if out.success => {
            let whole = match (duration_secs, probe_duration(paths, &guard.path)) {
                (Some(before), Some(after)) => after + 1. >= before,
                (_, after) => after.is_some(),
            };
            Ok(whole.then_some(guard))
        }
        _ => Ok(None),
    }
}

#[allow(clippy::too_many_arguments)]
fn write_recovered_mp4(
    src: &mut File,
    ref_info: &RefInfo,
    broken: &Path,
    video_samples: &[SampleEntry],
    audio_samples: &[SampleEntry],
    ffmpeg_paths: Option<&FfmpegPaths>,
    cancel: &AtomicBool,
    on_progress: &mut dyn FnMut(Option<f32>),
) -> Result<RecoverOutcome, MediaError> {
    let parent = broken
        .parent()
        .ok_or_else(|| MediaError::Failed("Invalid broken video path.".into()))?;
    let temp_path =
        fs_safe::create_sibling_temp_path(parent, &ref_info.ext).map_err(MediaError::Failed)?;
    let mut guard = TempFileGuard {
        path: temp_path,
        armed: true,
    };

    let duration_secs = mux_mp4(
        src,
        ref_info,
        video_samples,
        audio_samples,
        &guard.path,
        cancel,
        on_progress,
    )?;

    if let Some(paths) = ffmpeg_paths {
        on_progress(None);
        if !verify_with_ffprobe(&paths.ffprobe, &guard.path, cancel) {
            if cancel.load(Ordering::Relaxed) {
                return Err(MediaError::Canceled);
            }
            return Err(MediaError::Failed(
                "The rebuilt video still could not be read. Try another good video from the same camera.".into(),
            ));
        }
        let ordered = restore_frame_order(
            paths,
            &guard.path,
            &ref_info.ext,
            duration_secs,
            cancel,
            on_progress,
        )?;
        if let Some(ordered) = ordered {
            // The first file is deleted here.
            guard = ordered;
        }
    }

    let final_path = fs_safe::non_colliding_output_path(broken, &ref_info.ext, "recovered")
        .map_err(MediaError::Failed)?;
    crate::engine::move_no_replace(&guard.path, &final_path)
        .map_err(|e| MediaError::Failed(format!("Could not save recovered video: {e}")))?;
    guard.armed = false;

    Ok(RecoverOutcome {
        output_path: final_path,
        video_frames: video_samples.len(),
        audio_frames: audio_samples.len(),
        duration_secs,
        sound_lost: ref_info.has_sound && audio_samples.is_empty(),
    })
}

fn patch_ebml_segment_unknown_size(header: &mut [u8]) {
    let Some(pos) = header.windows(4).position(|w| w == MKV_SEGMENT_ID) else {
        return;
    };
    let vint_pos = pos + 4;
    if vint_pos >= header.len() {
        return;
    }
    let first = header[vint_pos];
    if first == 0 {
        return;
    }
    let width = first.leading_zeros() as usize + 1;
    if !(1..=8).contains(&width) || vint_pos + width > header.len() {
        return;
    }
    let unknown_first = if width == 8 {
        0x01
    } else {
        let shift = 8 - width;
        (1u8 << shift) | ((1u8 << shift) - 1)
    };
    header[vint_pos] = unknown_first;
    for b in &mut header[vint_pos + 1..vint_pos + width] {
        *b = 0xFF;
    }
}

fn find_first_mkv_cluster(
    file: &mut File,
    file_len: u64,
    cancel: &AtomicBool,
    on_progress: &mut dyn FnMut(Option<f32>),
) -> Result<Option<u64>, MediaError> {
    let mut buf = vec![0u8; SCAN_BUF_SIZE];
    let mut offset = 0u64;
    let mut last_pct = 999u32;

    while offset < file_len {
        if cancel.load(Ordering::Relaxed) {
            return Err(MediaError::Canceled);
        }
        let want = (file_len - offset).min(buf.len() as u64) as usize;
        if want < 5 {
            break;
        }
        file.seek(SeekFrom::Start(offset))
            .map_err(|e| MediaError::Failed(format!("Read error: {e}")))?;
        let mut got = 0usize;
        while got < want {
            let n = file
                .read(&mut buf[got..want])
                .map_err(|e| MediaError::Failed(format!("Read error: {e}")))?;
            if n == 0 {
                break;
            }
            got += n;
        }
        if got < 5 {
            break;
        }
        let pct = ((offset as f64 / file_len.max(1) as f64) * 100.0) as u32;
        if pct != last_pct {
            last_pct = pct;
            on_progress(Some(offset as f32 / file_len.max(1) as f32));
        }
        for i in 0..got - 4 {
            if buf[i..i + 4] == MKV_CLUSTER_ID && buf[i + 4] != 0 {
                return Ok(Some(offset + i as u64));
            }
        }
        if offset + got as u64 >= file_len {
            break;
        }
        offset += (got - 4) as u64;
    }
    Ok(None)
}

fn probe_duration(paths: &FfmpegPaths, file: &Path) -> Option<f64> {
    use super::MediaBackend;
    super::ffmpeg::FfmpegBackend::new(paths.clone())
        .probe(file)
        .ok()
        .and_then(|p| p.duration_secs)
}

/// Everything a good MKV or WebM has before its first block of video.
fn reference_mkv_header(reference: &Path) -> Result<Vec<u8>, MediaError> {
    let mut ref_file = File::open(crate::engine::extended_path(reference))
        .map_err(|e| MediaError::Failed(format!("Could not open the good video: {e}")))?;
    let ref_len = ref_file
        .metadata()
        .map_err(|e| MediaError::Failed(e.to_string()))?
        .len();
    let read_len = ref_len.min(MAX_REF_MKV_HEADER as u64) as usize;
    let mut ref_head = vec![0u8; read_len];
    ref_file
        .read_exact(&mut ref_head)
        .map_err(|e| MediaError::Failed(format!("Could not read the good video: {e}")))?;
    if !ref_head.starts_with(&MKV_EBML_MAGIC) {
        return Err(MediaError::Failed(
            "The good video must be an MKV or WebM.".into(),
        ));
    }
    let Some(cluster_pos) = ref_head.windows(4).position(|w| w == MKV_CLUSTER_ID) else {
        return Err(MediaError::Failed(
            "The good video could not be read.".into(),
        ));
    };
    let mut header = ref_head[..cluster_pos].to_vec();
    patch_ebml_segment_unknown_size(&mut header);
    Ok(header)
}

fn recover_mkv_with_reference(
    reference: &Path,
    broken: &Path,
    ffmpeg_paths: Option<&FfmpegPaths>,
    cancel: &AtomicBool,
    on_progress: &mut dyn FnMut(Option<f32>),
) -> Result<RecoverOutcome, MediaError> {
    let header = reference_mkv_header(reference)?;

    let mut broken_file = File::open(crate::engine::extended_path(broken))
        .map_err(|e| MediaError::Failed(format!("Could not open broken video: {e}")))?;
    let broken_len = broken_file
        .metadata()
        .map_err(|e| MediaError::Failed(e.to_string()))?
        .len();
    let Some(cluster_off) =
        find_first_mkv_cluster(&mut broken_file, broken_len, cancel, on_progress)?
    else {
        return Err(MediaError::Failed(
            "No playable video frames were found inside this file.".into(),
        ));
    };

    let parent = broken
        .parent()
        .ok_or_else(|| MediaError::Failed("Invalid broken video path.".into()))?;
    let broken_len_for_space = fs::symlink_metadata(crate::engine::extended_path(broken))
        .map(|m| m.len())
        .unwrap_or(0);
    let space_need = if ffmpeg_paths.is_some() {
        broken_len_for_space.saturating_mul(2)
    } else {
        broken_len_for_space
    };
    fs_safe::check_free_space(parent, fs_safe::required_space_for(space_need))
        .map_err(MediaError::Failed)?;
    let ext = broken
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .filter(|s| matches!(s.as_str(), "mkv" | "webm"))
        .unwrap_or_else(|| "mkv".into());
    let raw_tmp = fs_safe::create_sibling_temp_path(parent, &ext).map_err(MediaError::Failed)?;
    let mut raw_guard = TempFileGuard {
        path: raw_tmp.clone(),
        armed: true,
    };

    on_progress(Some(0.0));
    {
        let out_file = File::create(crate::engine::extended_path(&raw_tmp))
            .map_err(|e| MediaError::Failed(format!("Could not create output file: {e}")))?;
        let mut w = BufWriter::with_capacity(COPY_BUF_SIZE, out_file);
        w.write_all(&header)
            .map_err(|e| MediaError::Failed(e.to_string()))?;
        broken_file
            .seek(SeekFrom::Start(cluster_off))
            .map_err(|e| MediaError::Failed(e.to_string()))?;
        let total = broken_len.saturating_sub(cluster_off).max(1);
        let mut copy_buf = vec![0u8; COPY_BUF_SIZE];
        let mut written = 0u64;
        let mut last_pct = 999u32;
        loop {
            if cancel.load(Ordering::Relaxed) {
                return Err(MediaError::Canceled);
            }
            let n = broken_file
                .read(&mut copy_buf)
                .map_err(|e| MediaError::Failed(e.to_string()))?;
            if n == 0 {
                break;
            }
            w.write_all(&copy_buf[..n])
                .map_err(|e| MediaError::Failed(e.to_string()))?;
            written += n as u64;
            let pct = ((written as f64 / total as f64) * 100.0) as u32;
            if pct != last_pct {
                last_pct = pct;
                on_progress(Some(written as f32 / total as f32));
            }
        }
        w.flush()
            .map_err(|e| MediaError::Failed(format!("Could not finish writing output: {e}")))?;
    }

    let final_path = fs_safe::non_colliding_output_path(broken, &ext, "recovered")
        .map_err(MediaError::Failed)?;

    if let Some(paths) = ffmpeg_paths {
        on_progress(None);
        let clean_tmp =
            fs_safe::create_sibling_temp_path(parent, &ext).map_err(MediaError::Failed)?;
        let mut clean_guard = TempFileGuard {
            path: clean_tmp.clone(),
            armed: true,
        };
        let mut args = vec![
            OsString::from("-nostdin"),
            OsString::from("-y"),
            OsString::from("-v"),
            OsString::from("error"),
            OsString::from("-err_detect"),
            OsString::from("ignore_err"),
            OsString::from("-fflags"),
            OsString::from("+genpts+discardcorrupt"),
        ];
        super::ffmpeg::push_input_whitelists(&mut args);
        args.push(OsString::from("-i"));
        args.push(ffmpeg_file_arg(&raw_tmp));
        args.push(OsString::from("-map"));
        args.push(OsString::from("0"));
        args.push(OsString::from("-c"));
        args.push(OsString::from("copy"));
        args.push(ffmpeg_file_arg(&clean_tmp));
        if let Ok(out) = run_command_cancelable(&paths.ffmpeg, &args, cancel, None)
            && out.success
            && verify_with_ffprobe(&paths.ffprobe, &clean_tmp, cancel)
        {
            let duration_secs = probe_duration(paths, &clean_tmp);
            crate::engine::move_no_replace(&clean_tmp, &final_path)
                .map_err(|e| MediaError::Failed(format!("Could not save recovered video: {e}")))?;
            clean_guard.armed = false;
            return Ok(RecoverOutcome {
                output_path: final_path,
                video_frames: 0,
                audio_frames: 0,
                duration_secs,
                sound_lost: false,
            });
        }
        if !verify_with_ffprobe(&paths.ffprobe, &raw_tmp, cancel) {
            if cancel.load(Ordering::Relaxed) {
                return Err(MediaError::Canceled);
            }
            return Err(MediaError::Failed(
                "The rebuilt video still could not be read. Try another good video from the same camera.".into(),
            ));
        }
        let duration_secs = probe_duration(paths, &raw_tmp);
        crate::engine::move_no_replace(&raw_tmp, &final_path)
            .map_err(|e| MediaError::Failed(format!("Could not save recovered video: {e}")))?;
        raw_guard.armed = false;
        return Ok(RecoverOutcome {
            output_path: final_path,
            video_frames: 0,
            audio_frames: 0,
            duration_secs,
            sound_lost: false,
        });
    }

    crate::engine::move_no_replace(&raw_tmp, &final_path)
        .map_err(|e| MediaError::Failed(format!("Could not save recovered video: {e}")))?;
    raw_guard.armed = false;
    Ok(RecoverOutcome {
        output_path: final_path,
        video_frames: 0,
        audio_frames: 0,
        duration_secs: None,
        sound_lost: false,
    })
}

fn fallback_ffmpeg_remux(
    broken: &Path,
    paths: &FfmpegPaths,
    cancel: &AtomicBool,
    on_progress: &mut dyn FnMut(Option<f32>),
) -> Result<RecoverOutcome, MediaError> {
    let parent = broken
        .parent()
        .ok_or_else(|| MediaError::Failed("Invalid broken video path.".into()))?;
    let raw_ext = broken
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    let ext = match raw_ext.as_str() {
        "mp4" | "m4v" | "mov" | "mkv" | "webm" | "avi" | "flv" | "wmv" | "ts" | "mts" | "m2ts"
        | "mpg" | "mpeg" | "ogv" | "3gp" | "mxf" => raw_ext,
        _ => "mkv".into(),
    };
    let temp_path = fs_safe::create_sibling_temp_path(parent, &ext).map_err(MediaError::Failed)?;
    let mut guard = TempFileGuard {
        path: temp_path.clone(),
        armed: true,
    };

    on_progress(None);
    let mut args = vec![
        OsString::from("-nostdin"),
        OsString::from("-y"),
        OsString::from("-v"),
        OsString::from("error"),
        OsString::from("-progress"),
        OsString::from("pipe:1"),
        OsString::from("-err_detect"),
        OsString::from("ignore_err"),
        OsString::from("-fflags"),
        OsString::from("+genpts+discardcorrupt"),
    ];
    super::ffmpeg::push_input_whitelists(&mut args);
    args.push(OsString::from("-i"));
    args.push(ffmpeg_file_arg(broken));
    args.push(OsString::from("-map"));
    args.push(OsString::from("0"));
    // Timecode and other data tracks make FFmpeg refuse the whole file.
    args.push(OsString::from("-dn"));
    args.push(OsString::from("-ignore_unknown"));
    args.push(OsString::from("-c"));
    args.push(OsString::from("copy"));
    if matches!(ext.as_str(), "mp4" | "mov" | "m4v" | "3gp") {
        args.push(OsString::from("-movflags"));
        args.push(OsString::from("+faststart"));
    }
    args.push(ffmpeg_file_arg(&temp_path));
    let size = fs::metadata(crate::engine::extended_path(broken)).map_or(0, |m| m.len());
    let mut reader = ProgressReader::new("Recovering", None).or_by_size(size);
    let mut cb = |line: &str| {
        if let Some(step) = reader.read(line) {
            on_progress(step.fraction);
        }
    };
    let out = run_command_cancelable(&paths.ffmpeg, &args, cancel, Some(&mut cb));
    let out = out.map_err(super::ffmpeg::map_proc_err)?;
    if !out.success || !verify_with_ffprobe(&paths.ffprobe, &temp_path, cancel) {
        if cancel.load(Ordering::Relaxed) {
            return Err(MediaError::Canceled);
        }
        return Err(MediaError::Failed(
            "This video could not be rebuilt by itself. Add a good video from the same camera and try again.".into(),
        ));
    }
    let duration_secs = probe_duration(paths, &temp_path);
    let final_path = fs_safe::non_colliding_output_path(broken, &ext, "recovered")
        .map_err(MediaError::Failed)?;
    crate::engine::move_no_replace(&temp_path, &final_path)
        .map_err(|e| MediaError::Failed(format!("Could not save recovered video: {e}")))?;
    guard.armed = false;

    Ok(RecoverOutcome {
        output_path: final_path,
        video_frames: 0,
        audio_frames: 0,
        duration_secs,
        sound_lost: false,
    })
}

fn recover_mp4_with_reference(
    reference: &Path,
    broken: &Path,
    broken_len: u64,
    ffmpeg_paths: Option<&FfmpegPaths>,
    cancel: &AtomicBool,
    on_progress: &mut dyn FnMut(Option<f32>),
) -> Result<RecoverOutcome, MediaError> {
    on_progress(None);
    let ref_info = parse_reference(reference).map_err(MediaError::Failed)?;
    let mut broken_file = File::open(crate::engine::extended_path(broken))
        .map_err(|e| MediaError::Failed(format!("Could not open broken video: {e}")))?;
    let Some((mdat_start, mdat_end)) = find_mdat_range(&mut broken_file, broken_len) else {
        return Err(MediaError::Failed(
            "No playable video frames were found inside this file.".into(),
        ));
    };
    let Some((_, vc)) = ref_info.video.as_ref() else {
        return Err(MediaError::Failed(
            "The good video has no supported video track.".into(),
        ));
    };
    let ac = ref_info.audio.as_ref().map(|(_, c)| *c);
    let (video_samples, audio_samples) = scan_mdat(
        &mut broken_file,
        mdat_start,
        mdat_end,
        *vc,
        ac,
        &ref_info.known,
        ref_info.loose,
        cancel,
        on_progress,
    )?;
    if video_samples.is_empty() {
        return Err(MediaError::Failed(
            "No playable video frames were found inside this file.".into(),
        ));
    }
    write_recovered_mp4(
        &mut broken_file,
        &ref_info,
        broken,
        &video_samples,
        &audio_samples,
        ffmpeg_paths,
        cancel,
        on_progress,
    )
}

/// Whether two videos can share an index: MP4 needs MP4, and MKV needs MKV.
fn same_family(a: &Path, b: &Path) -> bool {
    let family = |p: &Path| {
        let ext = p.extension()?.to_str()?.to_ascii_lowercase();
        match ext.as_str() {
            "mp4" | "mov" | "m4v" | "3gp" => Some(0),
            "mkv" | "webm" => Some(1),
            _ => None,
        }
    };
    family(a).is_some() && family(a) == family(b)
}

/// Whether reading this file would first download it, as with OneDrive files kept online only.
fn is_online_only(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS,
        };
        meta.file_attributes() & (FILE_ATTRIBUTE_OFFLINE | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS)
            != 0
    }
    #[cfg(not(windows))]
    {
        let _ = meta;
        false
    }
}

/// Healthy videos beside the broken one, the ones filmed closest to it first.
fn nearby_videos(broken: &Path) -> Vec<PathBuf> {
    let Some(entries) = broken.parent().and_then(|dir| fs::read_dir(dir).ok()) else {
        return Vec::new();
    };
    let own = crate::engine::key(broken);
    let when = |p: &Path| fs::metadata(crate::engine::extended_path(p))?.modified();
    let filmed = when(broken).ok();
    let own_ext = broken.extension().map(|e| e.to_ascii_lowercase());
    let mut found: Vec<(bool, std::time::Duration, PathBuf)> = entries
        .filter_map(Result::ok)
        .take(5000)
        .map(|entry| entry.path())
        .filter(|p| same_family(p, broken) && crate::engine::key(p) != own)
        .filter_map(|p| {
            let meta = fs::symlink_metadata(crate::engine::extended_path(&p)).ok()?;
            if !meta.is_file()
                || crate::engine::is_reparse_or_symlink(&p, &meta)
                || is_online_only(&meta)
            {
                return None;
            }
            let apart = match (filmed, meta.modified().ok()) {
                (Some(a), Some(b)) => a.duration_since(b).unwrap_or_else(|e| e.duration()),
                _ => std::time::Duration::MAX,
            };
            let other_ext = p.extension().map(|e| e.to_ascii_lowercase()) != own_ext;
            Some((other_ext, apart, p))
        })
        .collect();
    found.sort();
    found.into_iter().map(|(_, _, p)| p).collect()
}

/// Finds a good video the broken one can borrow its index from: first the ones in `known`, which
/// already worked for another file, then the ones in the same folder.
pub fn find_reference(
    broken: &Path,
    known: &[PathBuf],
    paths: &FfmpegPaths,
    cancel: &AtomicBool,
) -> Option<PathBuf> {
    let mut best: Option<(f64, PathBuf)> = None;
    let mut tried = Vec::new();
    for candidate in known.iter().cloned().chain(nearby_videos(broken)) {
        if cancel.load(Ordering::Relaxed) || tried.len() >= MAX_CANDIDATES {
            break;
        }
        if tried.contains(&candidate) {
            continue;
        }
        let fit = reference_fit(&candidate, broken, paths, cancel);
        tried.push(candidate.clone());
        let Some(fit) = fit else { continue };
        if fit >= 0.9 {
            return Some(candidate);
        }
        if best.as_ref().is_none_or(|(score, _)| fit > *score) {
            best = Some((fit, candidate));
        }
    }
    best.map(|(_, path)| path)
}

/// Rebuilds the first seconds of `broken` with `reference` and plays them. Returns how much of
/// that part was understood, or `None` when the two do not belong together.
pub fn reference_fit(
    reference: &Path,
    broken: &Path,
    paths: &FfmpegPaths,
    cancel: &AtomicBool,
) -> Option<f64> {
    if !same_family(reference, broken)
        || inspect_broken(reference).mode != RecoveryMode::DirectSalvage
    {
        return None;
    }
    let ext = reference.extension()?.to_str()?.to_ascii_lowercase();
    let folder = TrialFolder::new()?;
    let trial = folder.0.join(format!("trial.{ext}"));
    let fit = if matches!(ext.as_str(), "mkv" | "webm") {
        trial_mkv(reference, broken, &trial, cancel)?
    } else {
        trial_mp4(reference, broken, &trial, cancel)?
    };
    plays(&trial, paths, cancel).then_some(fit)
}

/// A new folder of its own for a trial rebuild. The shared temp folder can hold a link with any
/// name that can be guessed, so nothing is written there directly.
struct TrialFolder(PathBuf);

impl TrialFolder {
    fn new() -> Option<Self> {
        static COUNT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let count = COUNT.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("ars-trial-{}-{count}", std::process::id()));
        #[allow(unused_mut)]
        let mut folder = fs::DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut folder, 0o700);
        // Fails when something with this name is already there, also when it is a link.
        folder.create(&path).ok()?;
        Some(Self(path))
    }
}

impl Drop for TrialFolder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn trial_mp4(reference: &Path, broken: &Path, dest: &Path, cancel: &AtomicBool) -> Option<f64> {
    let info = parse_reference(reference).ok()?;
    let vc = info.video.as_ref()?.1;
    let ac = info.audio.as_ref().map(|(_, codec)| *codec);
    let mut file = File::open(crate::engine::extended_path(broken)).ok()?;
    let len = file.metadata().ok()?.len();
    let (start, end) = find_mdat_range(&mut file, len)?;
    let end = end.min(start + TRIAL_BYTES);
    let (video, audio) = scan_mdat(
        &mut file,
        start,
        end,
        vc,
        ac,
        &info.known,
        info.loose,
        cancel,
        &mut |_| {},
    )
    .ok()?;
    let read_to = video
        .iter()
        .chain(&audio)
        .map(|s| s.offset + u64::from(s.size))
        .max()?;
    let found: u64 = video.iter().chain(&audio).map(|s| u64::from(s.size)).sum();
    let first_key = video.iter().position(|s| s.is_keyframe)?;
    let shown = &video[first_key..video.len().min(first_key + TRIAL_FRAMES)];
    mux_mp4(&mut file, &info, shown, &[], dest, cancel, &mut |_| {}).ok()?;
    Some(found as f64 / (read_to - start).max(1) as f64)
}

fn trial_mkv(reference: &Path, broken: &Path, dest: &Path, cancel: &AtomicBool) -> Option<f64> {
    let header = reference_mkv_header(reference).ok()?;
    let mut file = File::open(crate::engine::extended_path(broken)).ok()?;
    let len = file.metadata().ok()?.len();
    let start = find_first_mkv_cluster(&mut file, len, cancel, &mut |_| {}).ok()??;
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut out = File::create(dest).ok()?;
    out.write_all(&header).ok()?;
    std::io::copy(&mut file.take(TRIAL_BYTES), &mut out).ok()?;
    Some(1.)
}

/// Plays the start of a trial rebuild. A video from another camera makes the player complain
/// about nearly every frame.
fn plays(trial: &Path, paths: &FfmpegPaths, cancel: &AtomicBool) -> bool {
    let mut args: Vec<OsString> = ["-nostdin", "-v", "error"].map(OsString::from).into();
    super::ffmpeg::push_input_whitelists(&mut args);
    args.push(OsString::from("-i"));
    args.push(ffmpeg_file_arg(trial));
    let frames = TRIAL_FRAMES.to_string();
    let rest = ["-map", "0:v:0", "-frames:v", &frames, "-f", "null", "-"];
    args.extend(rest.map(OsString::from));
    let limit = Some(std::time::Duration::from_secs(30));
    super::process::run_command_cancelable_ex(&paths.ffmpeg, &args, cancel, limit, None, None)
        .is_ok_and(|out| {
            let complaints = out.stderr.lines().filter(|l| !l.trim().is_empty()).count();
            out.success && complaints * 10 <= TRIAL_FRAMES
        })
}

/// Recovers a corrupted or truncated video. Formats with intact headers (MKV, WebM,
/// AVI, FLV, TS, WMV, MPG, etc.) work without one; headerless MP4/MOV or
/// header-damaged MKV/WebM files borrow it from `reference`, a good video from the same camera.
/// Neither input file is modified.
pub fn recover_video(
    reference: Option<&Path>,
    broken: &Path,
    ffmpeg_paths: Option<&FfmpegPaths>,
    cancel: &AtomicBool,
    on_progress: &mut dyn FnMut(Option<f32>),
) -> Result<RecoverOutcome, MediaError> {
    let broken_meta = fs::symlink_metadata(crate::engine::extended_path(broken))
        .map_err(|e| MediaError::Failed(format!("Broken video unavailable: {e}")))?;
    if !broken_meta.file_type().is_file()
        || crate::engine::is_reparse_or_symlink(broken, &broken_meta)
    {
        return Err(MediaError::Failed(
            "Broken video must be a regular file.".into(),
        ));
    }
    if let Some(ref_p) = reference {
        let ref_meta = fs::symlink_metadata(crate::engine::extended_path(ref_p))
            .map_err(|e| MediaError::Failed(format!("The good video is not available: {e}")))?;
        if !ref_meta.file_type().is_file() || crate::engine::is_reparse_or_symlink(ref_p, &ref_meta)
        {
            return Err(MediaError::Failed(
                "The good video must be a regular file.".into(),
            ));
        }
    }
    let parent = broken
        .parent()
        .ok_or_else(|| MediaError::Failed("Invalid broken video path.".into()))?;
    fs_safe::check_free_space(parent, fs_safe::required_space_for(broken_meta.len()))
        .map_err(MediaError::Failed)?;

    let assessment = inspect_broken(broken);
    let ext = broken
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();

    match assessment.mode {
        RecoveryMode::DirectSalvage => {
            let Some(paths) = ffmpeg_paths else {
                return Err(MediaError::Failed(
                    "Download FFmpeg first to recover this file.".into(),
                ));
            };
            match fallback_ffmpeg_remux(broken, paths, cancel, on_progress) {
                Ok(out) => Ok(out),
                Err(MediaError::Canceled) => Err(MediaError::Canceled),
                Err(direct_err) => {
                    let found = match reference {
                        Some(chosen) => Some(chosen.to_path_buf()),
                        None => find_reference(broken, &[], paths, cancel),
                    };
                    if let Some(ref_p) = found.as_deref() {
                        if matches!(ext.as_str(), "mkv" | "webm") {
                            recover_mkv_with_reference(
                                ref_p,
                                broken,
                                ffmpeg_paths,
                                cancel,
                                on_progress,
                            )
                        } else if matches!(ext.as_str(), "mp4" | "mov" | "m4v" | "3gp") {
                            recover_mp4_with_reference(
                                ref_p,
                                broken,
                                broken_meta.len(),
                                ffmpeg_paths,
                                cancel,
                                on_progress,
                            )
                        } else {
                            Err(direct_err)
                        }
                    } else {
                        Err(direct_err)
                    }
                }
            }
        }
        RecoveryMode::NeedsReferenceMp4 => {
            let Some(ref_p) = reference else {
                return Err(MediaError::Failed(NEEDS_GOOD_VIDEO.into()));
            };
            recover_mp4_with_reference(
                ref_p,
                broken,
                broken_meta.len(),
                ffmpeg_paths,
                cancel,
                on_progress,
            )
        }
        RecoveryMode::NeedsReferenceMkv => {
            let Some(ref_p) = reference else {
                return Err(MediaError::Failed(NEEDS_GOOD_VIDEO.into()));
            };
            recover_mkv_with_reference(ref_p, broken, ffmpeg_paths, cancel, on_progress)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::MediaBackend;
    use crate::media::ffmpeg::FfmpegBackend;
    use crate::media::install::discover_ffmpeg;

    fn make_mp4(ffmpeg: &Path, dest: &Path, duration: &str) {
        let args = vec![
            OsString::from("-nostdin"),
            OsString::from("-y"),
            OsString::from("-v"),
            OsString::from("error"),
            OsString::from("-f"),
            OsString::from("lavfi"),
            OsString::from("-i"),
            OsString::from(format!("testsrc=duration={duration}:size=320x180:rate=30")),
            OsString::from("-f"),
            OsString::from("lavfi"),
            OsString::from("-i"),
            OsString::from(format!(
                "sine=frequency=440:sample_rate=48000:duration={duration}"
            )),
            OsString::from("-c:v"),
            OsString::from("libx264"),
            OsString::from("-pix_fmt"),
            OsString::from("yuv420p"),
            OsString::from("-c:a"),
            OsString::from("aac"),
            OsString::from("-ac"),
            OsString::from("2"),
            OsString::from("-b:a"),
            OsString::from("128k"),
            ffmpeg_file_arg(dest),
        ];
        let cancel = AtomicBool::new(false);
        let out = run_command_cancelable(ffmpeg, &args, &cancel, None).unwrap();
        assert!(out.success, "make_mp4 failed: {}", out.stderr);
    }

    #[test]
    fn recovers_truncated_mp4_with_zeroed_mdat_size() {
        let Some(paths) = discover_ffmpeg(&crate::engine::data_dir()) else {
            return;
        };
        let backend = FfmpegBackend::new(paths.clone());
        let root = std::env::temp_dir().join(format!("ars-rec-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();

        let ref_mp4 = root.join("working_ref.mp4");
        let full_mp4 = root.join("full.mp4");
        let broken_mp4 = root.join("crashed.mp4");
        make_mp4(&paths.ffmpeg, &ref_mp4, "2");
        make_mp4(&paths.ffmpeg, &full_mp4, "3");

        // Truncate last 20% (destroys moov at end) and zero mdat size like an OBS crash.
        let mut bytes = fs::read(&full_mp4).unwrap();
        let new_len = (bytes.len() as f64 * 0.80) as usize;
        bytes.truncate(new_len);
        if let Some(pos) = bytes.windows(4).position(|w| w == b"mdat")
            && pos >= 4
        {
            bytes[pos - 4..pos].copy_from_slice(&0u32.to_be_bytes());
        }
        fs::write(&broken_mp4, &bytes).unwrap();

        assert!(
            backend.probe(&broken_mp4).is_err(),
            "broken mp4 should fail normal ffprobe"
        );

        let cancel = AtomicBool::new(false);
        let outcome = recover_video(
            Some(&ref_mp4),
            &broken_mp4,
            Some(&paths),
            &cancel,
            &mut |_| {},
        )
        .expect("recovery should succeed");

        assert!(
            outcome.video_frames > 30,
            "got {} video frames",
            outcome.video_frames
        );
        assert!(
            outcome.audio_frames > 50,
            "got {} audio frames",
            outcome.audio_frames
        );
        assert!(outcome.output_path.exists());
        assert!(broken_mp4.exists(), "broken input must remain untouched");
        assert!(ref_mp4.exists(), "reference input must remain untouched");

        let probe = backend.probe(&outcome.output_path).unwrap();
        assert_eq!(probe.count(super::super::StreamKind::Video), 1);
        assert_eq!(probe.count(super::super::StreamKind::Audio), 1);
        assert!(probe.duration_secs.unwrap_or(0.0) > 1.5);

        // Verify full decode succeeds cleanly.
        let check_args = vec![
            OsString::from("-nostdin"),
            OsString::from("-v"),
            OsString::from("error"),
            OsString::from("-i"),
            ffmpeg_file_arg(&outcome.output_path),
            OsString::from("-f"),
            OsString::from("null"),
            OsString::from("-"),
        ];
        let dec = run_command_cancelable(&paths.ffmpeg, &check_args, &cancel, None).unwrap();
        assert!(dec.success, "recovered decode failed: {}", dec.stderr);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn recovers_truncated_mkv_without_reference() {
        let Some(paths) = discover_ffmpeg(&crate::engine::data_dir()) else {
            return;
        };
        let backend = FfmpegBackend::new(paths.clone());
        let root = std::env::temp_dir().join(format!("ars-mkv-trunc-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();

        let full_mkv = root.join("full.mkv");
        let broken_mkv = root.join("cut.mkv");
        make_mp4(&paths.ffmpeg, &full_mkv, "3");

        let mut bytes = fs::read(&full_mkv).unwrap();
        bytes.truncate((bytes.len() as f64 * 0.75) as usize);
        fs::write(&broken_mkv, &bytes).unwrap();

        assert_eq!(
            inspect_broken(&broken_mkv).mode,
            RecoveryMode::DirectSalvage
        );
        let cancel = AtomicBool::new(false);
        let outcome = recover_video(None, &broken_mkv, Some(&paths), &cancel, &mut |_| {})
            .expect("truncated MKV should recover without reference");
        let probe = backend.probe(&outcome.output_path).unwrap();
        assert_eq!(probe.count(super::super::StreamKind::Video), 1);
        assert_eq!(probe.count(super::super::StreamKind::Audio), 1);
        assert!(probe.duration_secs.unwrap_or(0.0) > 1.5);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn recovers_header_damaged_mkv_with_reference() {
        let Some(paths) = discover_ffmpeg(&crate::engine::data_dir()) else {
            return;
        };
        let backend = FfmpegBackend::new(paths.clone());
        let root = std::env::temp_dir().join(format!("ars-mkv-hdr-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();

        let ref_mkv = root.join("ref.mkv");
        let full_mkv = root.join("full.mkv");
        let broken_mkv = root.join("damaged_hdr.mkv");
        make_mp4(&paths.ffmpeg, &ref_mkv, "2");
        make_mp4(&paths.ffmpeg, &full_mkv, "3");

        // Zero out everything up to the first Cluster (destroys EBML/Info/Tracks).
        let mut bytes = fs::read(&full_mkv).unwrap();
        let cluster_pos = bytes
            .windows(4)
            .position(|w| w == MKV_CLUSTER_ID)
            .expect("synthetic MKV should contain a Cluster");
        bytes[..cluster_pos].fill(0);
        fs::write(&broken_mkv, &bytes).unwrap();

        assert_eq!(
            inspect_broken(&broken_mkv).mode,
            RecoveryMode::NeedsReferenceMkv
        );
        assert!(
            backend.probe(&broken_mkv).is_err(),
            "header-damaged MKV should fail normal ffprobe"
        );

        let cancel = AtomicBool::new(false);
        let outcome = recover_video(
            Some(&ref_mkv),
            &broken_mkv,
            Some(&paths),
            &cancel,
            &mut |_| {},
        )
        .expect("header-damaged MKV should recover with reference");

        let probe = backend.probe(&outcome.output_path).unwrap();
        assert_eq!(probe.count(super::super::StreamKind::Video), 1);
        assert_eq!(probe.count(super::super::StreamKind::Audio), 1);
        assert!(probe.duration_secs.unwrap_or(0.0) > 1.0);

        let check_args = vec![
            OsString::from("-nostdin"),
            OsString::from("-v"),
            OsString::from("error"),
            OsString::from("-i"),
            ffmpeg_file_arg(&outcome.output_path),
            OsString::from("-f"),
            OsString::from("null"),
            OsString::from("-"),
        ];
        let dec = run_command_cancelable(&paths.ffmpeg, &check_args, &cancel, None).unwrap();
        assert!(dec.success, "recovered MKV decode failed: {}", dec.stderr);

        let _ = fs::remove_dir_all(&root);
    }

    /// Cuts off the end of an MP4, where its index is.
    fn cut_index(full: &Path, broken: &Path) {
        let mut bytes = fs::read(full).unwrap();
        bytes.truncate(bytes.len() * 4 / 5);
        fs::write(broken, &bytes).unwrap();
    }

    #[test]
    fn the_matching_good_video_is_found_in_the_folder() {
        let Some(paths) = discover_ffmpeg(&crate::engine::data_dir()) else {
            return;
        };
        let root = std::env::temp_dir().join(format!("ars-find-ref-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let cancel = AtomicBool::new(false);
        let run = |args: &[&str], dest: &Path| {
            let mut all: Vec<OsString> = args.iter().map(OsString::from).collect();
            all.push(ffmpeg_file_arg(dest));
            let out = run_command_cancelable(&paths.ffmpeg, &all, &cancel, None).unwrap();
            assert!(out.success, "{}", out.stderr);
        };
        let full = root.join("full.mp4");
        let broken = root.join("clip 2.mp4");
        make_mp4(&paths.ffmpeg, &full, "3");
        cut_index(&full, &broken);
        fs::remove_file(&full).unwrap();
        assert_eq!(
            inspect_broken(&broken).mode,
            RecoveryMode::NeedsReferenceMp4
        );

        // A video from another camera, a broken neighbour and an MKV are no help.
        let other = root.join("other camera.mp4");
        let input = ["-nostdin", "-y", "-v", "error", "-f", "lavfi", "-i"];
        let smaller = [
            "testsrc2=duration=2:size=640x480:rate=25",
            "-c:v",
            "libx264",
        ];
        let options = ["-profile:v", "baseline", "-pix_fmt", "yuv420p", "-qp", "35"];
        run(&[&input[..], &smaller[..], &options[..]].concat(), &other);
        fs::copy(&broken, root.join("also broken.mp4")).unwrap();
        make_mp4(&paths.ffmpeg, &root.join("clip.mkv"), "1");
        assert_eq!(find_reference(&broken, &[], &paths, &cancel), None);
        assert_eq!(reference_fit(&other, &broken, &paths, &cancel), None);

        let good = root.join("clip 1.mp4");
        make_mp4(&paths.ffmpeg, &good, "2");
        let found = find_reference(&broken, &[], &paths, &cancel);
        assert_eq!(found.as_ref(), Some(&good));
        assert!(reference_fit(&good, &broken, &paths, &cancel).unwrap() > 0.9);
        let files = || fs::read_dir(&root).unwrap().count();
        assert_eq!(files(), 5, "looking must not leave files behind");
        let done = recover_video(
            found.as_deref(),
            &broken,
            Some(&paths),
            &cancel,
            &mut |_| {},
        );
        assert!(done.unwrap().video_frames > 30);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn recovered_frames_play_in_the_right_order_and_lost_sound_is_told() {
        let Some(paths) = discover_ffmpeg(&crate::engine::data_dir()) else {
            return;
        };
        let root = std::env::temp_dir().join(format!("ars-order-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let cancel = AtomicBool::new(false);
        // FFmpeg can sort H.265 frames since 8.1. Ars comes with a newer one, but the tests may
        // run with an older one.
        let help = std::process::Command::new(&paths.ffmpeg)
            .args(["-v", "error", "-h", "bsf=dts2pts"])
            .output()
            .unwrap();
        let sorts_h265 = String::from_utf8_lossy(&help.stdout).contains("hevc");
        // OBS and many cameras store frames out of order (B-frames), some with plain PCM sound.
        for (codec, name, sound, keeps_sound) in [
            ("libx264", "obs.mp4", "aac", true),
            ("libx265", "phone.mp4", "aac", true),
            ("libx264", "camera.mov", "pcm_s16le", true),
            ("libx264", "camera 24.mov", "pcm_s24le", true),
            ("libx264", "door bell.mov", "pcm_mulaw", true),
            ("libx264", "movie.mp4", "eac3", true),
            // These kinds of sound cannot be rebuilt, so Ars has to say so.
            ("libx264", "old.mov", "mp3", false),
            ("libx264", "call.mp4", "libopus", false),
        ] {
            if codec == "libx265" && !sorts_h265 {
                continue;
            }
            let make = |file: &Path, seconds: &str| {
                let picture = format!("testsrc2=duration={seconds}:size=320x180:rate=30");
                let tone = format!("sine=duration={seconds}:sample_rate=48000");
                std::process::Command::new(&paths.ffmpeg)
                    .args([
                        "-nostdin", "-y", "-v", "error", "-f", "lavfi", "-i", &picture,
                    ])
                    .args(["-f", "lavfi", "-i", &tone, "-c:v", codec, "-bf", "3"])
                    .args(["-pix_fmt", "yuv420p", "-c:a", sound])
                    .arg(file)
                    .output()
                    .unwrap()
                    .status
                    .success()
            };
            let good = root.join(format!("good {name}"));
            let broken = root.join(name);
            if !make(&good, "2") || !make(&broken, "4") {
                let may_miss = [codec, sound]
                    .iter()
                    .any(|c| ["libx265", "libopus"].contains(c));
                assert!(may_miss, "{name}: only these are missing in some builds");
                continue;
            }
            cut_index(&broken, &broken);
            assert_eq!(
                inspect_broken(&broken).mode,
                RecoveryMode::NeedsReferenceMp4
            );
            let done = recover_video(Some(&good), &broken, Some(&paths), &cancel, &mut |_| {});
            let done = done.unwrap();
            assert_eq!(done.sound_lost, !keeps_sound, "{name}");
            let out = std::process::Command::new(&paths.ffprobe)
                .args(["-v", "error", "-select_streams", "v:0"])
                .args(["-show_entries", "frame=pts_time", "-of", "csv=p=0"])
                .arg(ffmpeg_file_arg(&done.output_path))
                .output()
                .unwrap();
            let times: Vec<f64> = String::from_utf8_lossy(&out.stdout)
                .lines()
                .filter_map(|l| l.trim().trim_end_matches(',').parse().ok())
                .collect();
            assert!(times.len() > 60, "{name}: only {} frames", times.len());
            let steady = times
                .windows(2)
                .filter(|t| (t[1] - t[0] - 1. / 30.).abs() < 0.005);
            let steady = steady.count();
            assert!(
                steady + 4 >= times.len(),
                "{name}: {steady} of {}",
                times.len()
            );
            if keeps_sound {
                let out = std::process::Command::new(&paths.ffmpeg)
                    .args(["-v", "error", "-i"])
                    .arg(ffmpeg_file_arg(&done.output_path))
                    .args(["-map", "0:a", "-f", "s16le", "-ac", "1", "-ar", "8000", "-"])
                    .output()
                    .unwrap();
                let complaints = String::from_utf8_lossy(&out.stderr).into_owned();
                assert_eq!(complaints, "", "{name}");
                let seconds = out.stdout.len() as f64 / 16_000.;
                let picture = times.len() as f64 / 30.;
                assert!(
                    (seconds - picture).abs() < 0.3,
                    "{name}: {seconds} of {picture} s"
                );
                // A steady tone crosses zero 880 times a second. Noise would do so far more often.
                let wave: Vec<i16> = out
                    .stdout
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|b| i16::from_le_bytes(*b))
                    .collect();
                let crossed = wave.windows(2).filter(|w| (w[0] < 0) != (w[1] < 0)).count();
                let rate = crossed as f64 / seconds;
                assert!((rate - 880.).abs() < 90., "{name}: {rate}");
            }
            let left = fs::read_dir(&root).unwrap().filter_map(Result::ok);
            let left = left.filter(|e| e.file_name().to_string_lossy().starts_with(".ars"));
            assert_eq!(left.count(), 0, "temporary files must be gone");
        }
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_crashed_avi_recording_is_told_from_a_finished_one() {
        let finished = [&b"RIFF"[..], &1000u32.to_le_bytes(), b"AVI "].concat();
        assert!(!avi_is_cut_off(&finished, 1008));
        assert!(avi_is_cut_off(&finished, 900));
        let crashed = [&b"RIFF"[..], &0u32.to_le_bytes(), b"AVI "].concat();
        assert!(avi_is_cut_off(&crashed, 5000));
        assert!(!avi_is_cut_off(b"\x47\x40\x11", 5000), "not an AVI");
    }

    #[test]
    fn a_headerless_mkv_finds_its_good_video_too() {
        let Some(paths) = discover_ffmpeg(&crate::engine::data_dir()) else {
            return;
        };
        let root = std::env::temp_dir().join(format!("ars-find-mkv-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let cancel = AtomicBool::new(false);
        let good = root.join("a.mkv");
        let broken = root.join("b.mkv");
        make_mp4(&paths.ffmpeg, &good, "2");
        make_mp4(&paths.ffmpeg, &broken, "3");
        let mut bytes = fs::read(&broken).unwrap();
        let cluster = bytes.windows(4).position(|w| w == MKV_CLUSTER_ID).unwrap();
        bytes[..cluster].fill(0);
        fs::write(&broken, &bytes).unwrap();
        assert_eq!(find_reference(&broken, &[], &paths, &cancel), Some(good));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn keyframes_larger_than_one_read_are_all_found() {
        let path = std::env::temp_dir().join(format!("ars-bigframes-{}.bin", std::process::id()));
        // Eight 1.5 MB keyframes back to back, the size a 4K camera writes.
        const FRAME: usize = 1_500_000;
        let mut data = Vec::with_capacity(FRAME * 8);
        for _ in 0..8 {
            data.extend_from_slice(&((FRAME - 4) as u32).to_be_bytes());
            data.extend_from_slice(&[0x65, 0x88]);
            data.resize(data.len() + FRAME - 6, 0xFF);
        }
        fs::write(&path, &data).unwrap();
        let (video, audio) = scan_mdat(
            &mut File::open(&path).unwrap(),
            0,
            data.len() as u64,
            VideoCodec::H264 {
                nal_len_size: 4,
                max_sample: FRAME * 3,
            },
            None,
            &[],
            false,
            &AtomicBool::new(false),
            &mut |_| {},
        )
        .unwrap();
        let _ = fs::remove_file(&path);
        assert!(audio.is_empty());
        assert_eq!(video.len(), 8);
        for (i, sample) in video.iter().enumerate() {
            assert_eq!(sample.offset, (i * FRAME) as u64);
            assert!(sample.is_keyframe);
        }
    }
}
