//! Finds out what is in a file, and whether this engine can play it.
use super::*;

fn parse_clock_tag(text: &str) -> Option<f64> {
    let mut secs = 0.0;
    for part in text.split(':') {
        secs = secs * 60.0 + part.trim().parse::<f64>().ok()?;
    }
    (secs.is_finite() && secs > 0.0).then_some(secs)
}

fn has_rotation(par: *mut c_void) -> bool {
    let (list, count) = unsafe { ffi::par_coded_side_data(par) };
    if list.is_null() || count <= 0 {
        return false;
    }
    for i in 0..count as usize {
        let sd = unsafe { &*list.add(i) };
        if sd.kind == ffi::AV_PKT_DATA_DISPLAYMATRIX && sd.size >= 36 && !sd.data.is_null() {
            let m: [i32; 9] = unsafe { std::ptr::read_unaligned(sd.data.cast()) };
            let across = f64::from(m[0]).hypot(f64::from(m[3]));
            let down = f64::from(m[1]).hypot(f64::from(m[4]));
            if across > 0.0 && down > 0.0 {
                let angle = (f64::from(m[1]) / down)
                    .atan2(f64::from(m[0]) / across)
                    .to_degrees();
                if angle.abs() > 1.0 || m[0] < 0 || m[4] < 0 {
                    return true;
                }
            }
        }
    }
    false
}

/// Whether it can be decoded and turned into what is on the screen without any help: plain colors,
/// whole pictures, not turned.
fn can_show(api: &FfmpegApi, par: *mut c_void) -> bool {
    let codec_id = unsafe { ffi::par_codec_id(par) };
    if !matches!(
        codec_id,
        ffi::AV_CODEC_ID_H264 | ffi::AV_CODEC_ID_HEVC | ffi::AV_CODEC_ID_VP9 | ffi::AV_CODEC_ID_AV1
    ) {
        return false;
    }
    let sides = unsafe { [ffi::par_width(par), ffi::par_height(par)] };
    if sides.iter().any(|s| !(1..=MAX_SIDE as i32).contains(s)) {
        return false;
    }
    let pixels = unsafe { ffi::par_format(par) };
    let is_deep = matches!(pixels, ffi::AV_PIX_FMT_YUV420P10LE | ffi::AV_PIX_FMT_P010LE);
    let is_plain = matches!(
        pixels,
        ffi::AV_PIX_FMT_YUV420P | ffi::AV_PIX_FMT_YUVJ420P | ffi::AV_PIX_FMT_NV12
    );
    // No graphics card decodes H.264 with 10 bits.
    let is_known =
        is_plain || (is_deep && (cfg!(not(windows)) || codec_id != ffi::AV_CODEC_ID_H264));
    let is_interlaced = matches!(
        unsafe { ffi::par_field_order(par) },
        ffi::AV_FIELD_TT | ffi::AV_FIELD_BB | ffi::AV_FIELD_TB | ffi::AV_FIELD_BT
    );
    let is_hdr = matches!(
        unsafe { ffi::par_color_trc(par) },
        ffi::AVCOL_TRC_SMPTE2084 | ffi::AVCOL_TRC_ARIB_STD_B67
    );
    is_known
        && !is_interlaced
        && !is_hdr
        && unsafe { ffi::par_color_space(par) } != ffi::AVCOL_SPC_RGB
        && !has_rotation(par)
        && has_decoder(api, codec_id)
}

#[cfg(windows)]
fn has_decoder(api: &FfmpegApi, codec_id: c_int) -> bool {
    supports_d3d11va(api, decoder_for(api, codec_id))
}

#[cfg(not(windows))]
fn has_decoder(api: &FfmpegApi, codec_id: c_int) -> bool {
    !decoder_for(api, codec_id).is_null()
}

/// The processor has to do everything there, so what is too much for one or two cores is left to
/// the other engine. That one can ask a graphics card, and leave out pictures.
fn is_too_much([w, h]: [u32; 2], fps: f64) -> bool {
    const MOST: f64 = 1920.0 * 1088.0 * 61.0;
    cfg!(not(windows)) && f64::from(w) * f64::from(h) * fps > MOST
}

/// Files without a label are read the way every player does: by their size.
fn color_of(par: *mut c_void) -> VideoColorSpace {
    let is_full = unsafe { ffi::par_format(par) } == ffi::AV_PIX_FMT_YUVJ420P
        || unsafe { ffi::par_color_range(par) } == ffi::AVCOL_RANGE_JPEG;
    let is_big = unsafe { ffi::par_width(par) >= 1280 || ffi::par_height(par) > 576 };
    let is_modern = match unsafe { ffi::par_color_space(par) } {
        ffi::AVCOL_SPC_BT2020_NCL | ffi::AVCOL_SPC_BT2020_CL | ffi::AVCOL_SPC_ICTCP => {
            return VideoColorSpace::Bt2020Studio;
        }
        ffi::AVCOL_SPC_BT470BG
        | ffi::AVCOL_SPC_SMPTE170M
        | ffi::AVCOL_SPC_SMPTE240M
        | ffi::AVCOL_SPC_FCC => false,
        ffi::AVCOL_SPC_BT709 => true,
        _ => is_big,
    };
    match (is_modern, is_full) {
        (true, true) => VideoColorSpace::Bt709Full,
        (true, false) => VideoColorSpace::Bt709Studio,
        (false, true) => VideoColorSpace::Bt601Full,
        (false, false) => VideoColorSpace::Bt601Studio,
    }
}

pub(super) fn decoder_for(api: &FfmpegApi, codec_id: c_int) -> *const c_void {
    if cfg!(windows) && codec_id == ffi::AV_CODEC_ID_AV1 {
        // The usual one is dav1d, which leaves the graphics card out.
        return unsafe { (api.avcodec_find_decoder_by_name)(c"av1".as_ptr()) };
    }
    unsafe { (api.avcodec_find_decoder)(codec_id) }
}

#[cfg(windows)]
fn supports_d3d11va(api: &FfmpegApi, codec: *const c_void) -> bool {
    if codec.is_null() {
        return false;
    }
    for i in 0..64 {
        let cfg = unsafe { (api.avcodec_get_hw_config)(codec, i) };
        if cfg.is_null() {
            break;
        }
        let cfg = unsafe { &*cfg };
        if (cfg.methods & ffi::AV_CODEC_HW_CONFIG_METHOD_HW_DEVICE_CTX) != 0
            && cfg.device_type == ffi::AV_HWDEVICE_TYPE_D3D11VA
            && cfg.pix_fmt == ffi::AV_PIX_FMT_D3D11
        {
            return true;
        }
    }
    false
}

/// What is in the file, or `None` when the graphics card cannot decode and show it all by itself.
pub(super) fn look_at(api: &FfmpegApi, fmt: *mut c_void) -> Option<(Info, StreamMeta)> {
    let format_name = unsafe { ffi::fmt_iformat_name(fmt) }.unwrap_or_default();
    let can_jump = matches!(format_name.as_str(), "mpegts" | "mpeg");
    let counts_from_zero = format_name.contains("matroska") || format_name == "asf";
    let fmt_start = unsafe { ffi::fmt_start_time(fmt) };
    let start_sec = if fmt_start == ffi::AV_NOPTS_VALUE {
        0.0
    } else {
        fmt_start as f64 / ffi::AV_TIME_BASE as f64
    };
    let from_start = |end: f64| {
        let end = if counts_from_zero && end > start_sec.max(0.0) {
            end - start_sec.max(0.0)
        } else {
            end
        };
        (end > 0.0).then_some(end)
    };

    let nb_streams = unsafe { ffi::fmt_nb_streams(fmt) } as usize;
    let mut info = Info::default();
    let mut video_candidates: Vec<(bool, u64, StreamMeta, VideoInfo)> = Vec::new();
    let mut longest_end: Option<f64> = None;

    for i in 0..nb_streams.min(MAX_TRACKS) {
        let st = unsafe { ffi::fmt_stream(fmt, i as u32) };
        if st.is_null() {
            continue;
        }
        let par = unsafe { ffi::stream_codecpar(st) };
        if par.is_null() {
            continue;
        }
        let index = unsafe { ffi::stream_index(st) };
        let codec_type = unsafe { ffi::par_codec_type(par) };
        let codec_id = unsafe { ffi::par_codec_id(par) };
        let disp = unsafe { ffi::stream_disposition(st) };
        let meta = unsafe { ffi::stream_metadata(st) };
        let tb = unsafe { ffi::stream_time_base(st) };
        let st_start = tb
            .secs(unsafe { ffi::stream_start_time(st) })
            .unwrap_or(start_sec);
        let st_end = ffi::dict_tag(api, meta, c"DURATION")
            .as_deref()
            .and_then(parse_clock_tag)
            .and_then(from_start)
            .or_else(|| {
                tb.secs(unsafe { ffi::stream_duration(st) })
                    .map(|d| d + (st_start - start_sec).max(0.0))
                    .filter(|d| *d > 0.0)
            });
        if let Some(end) = st_end {
            longest_end = Some(longest_end.map_or(end, |prev| prev.max(end)));
        }
        let flag = |bit: c_int| (disp & bit) != 0;
        let codec_name =
            unsafe { ffi::cstr_to_string((api.avcodec_get_name)(codec_id)) }.unwrap_or_default();
        let track = || Track {
            stream: Some(index as u32),
            file: None,
            codec: codec_name.clone(),
            language: ffi::dict_tag(api, meta, c"language")
                .filter(|l| !l.eq_ignore_ascii_case("und")),
            title: ffi::dict_tag(api, meta, c"title"),
            channels: None,
            is_default: flag(ffi::AV_DISPOSITION_DEFAULT),
            is_forced: flag(ffi::AV_DISPOSITION_FORCED),
            is_picture: false,
        };
        match codec_type {
            ffi::AVMEDIA_TYPE_VIDEO => {
                if flag(ffi::AV_DISPOSITION_ATTACHED_PIC)
                    || flag(ffi::AV_DISPOSITION_TIMED_THUMBNAILS)
                {
                    continue;
                }
                if !can_show(api, par) {
                    return None;
                }
                let w = unsafe { ffi::par_width(par) } as u32;
                let h = unsafe { ffi::par_height(par) } as u32;
                let sar = unsafe { ffi::par_sar(par) }
                    .as_f64()
                    .filter(|r| (0.05..=20.0).contains(r))
                    .unwrap_or(1.0);
                let display_w = if (sar - 1.0).abs() < 0.001 {
                    w
                } else {
                    ((f64::from(w) * sar).round() as u32).clamp(1, MAX_SIDE)
                };
                let avg = unsafe { ffi::stream_avg_frame_rate(st) }
                    .as_f64()
                    .filter(|f| (0.05..=1000.0).contains(f));
                let rfr = unsafe { ffi::stream_r_frame_rate(st) }
                    .as_f64()
                    .filter(|f| (1.0..=240.0).contains(f));
                let fps = avg.or(rfr).unwrap_or(25.0);
                if is_too_much([w, h], fps) {
                    return None;
                }
                video_candidates.push((
                    flag(ffi::AV_DISPOSITION_DEFAULT),
                    u64::from(w) * u64::from(h),
                    StreamMeta {
                        index,
                        start_secs: start_sec,
                        color: color_of(par),
                        width: w,
                        height: h,
                        can_jump,
                    },
                    VideoInfo {
                        width: display_w,
                        height: h,
                        fps,
                        codec: codec_name,
                        is_hdr: false,
                        is_interlaced: false,
                    },
                ));
            }
            ffi::AVMEDIA_TYPE_AUDIO if !codec_name.is_empty() && codec_name != "unknown" => {
                let channels = unsafe { ffi::par_ch_layout(par).nb_channels };
                info.audio.push(Track {
                    channels: (channels > 0).then_some(channels as u32),
                    ..track()
                });
            }
            ffi::AVMEDIA_TYPE_SUBTITLE => {
                let is_picture = matches!(
                    codec_id,
                    ffi::AV_CODEC_ID_HDMV_PGS_SUBTITLE
                        | ffi::AV_CODEC_ID_DVD_SUBTITLE
                        | ffi::AV_CODEC_ID_DVB_SUBTITLE
                        | ffi::AV_CODEC_ID_XSUB
                );
                let is_unusual = codec_name.is_empty()
                    || codec_name == "unknown"
                    || matches!(
                        codec_id,
                        ffi::AV_CODEC_ID_DVB_TELETEXT
                            | ffi::AV_CODEC_ID_EIA_608
                            | ffi::AV_CODEC_ID_ARIB_CAPTION
                            | ffi::AV_CODEC_ID_HDMV_TEXT_SUBTITLE
                    );
                if !is_unusual {
                    info.subtitles.push(Track {
                        is_picture,
                        ..track()
                    });
                }
            }
            _ => {}
        }
    }

    let (_, _, meta, video) = video_candidates
        .into_iter()
        .max_by_key(|(is_default, area, ..)| (*is_default, *area))?;
    info.video = Some(video);

    let fmt_dur = unsafe { ffi::fmt_duration(fmt) };
    let fmt_dur = (fmt_dur != ffi::AV_NOPTS_VALUE && fmt_dur > 0)
        .then_some(fmt_dur as f64 / ffi::AV_TIME_BASE as f64)
        .and_then(from_start);
    info.duration = fmt_dur.or(longest_end).filter(|d| *d < 3_600_000.0);
    let nb_chap = unsafe { ffi::fmt_nb_chapters(fmt) } as usize;
    for i in 0..nb_chap.min(MAX_CHAPTERS) {
        let ch = unsafe { ffi::fmt_chapter(fmt, i as u32) };
        if ch.is_null() {
            continue;
        }
        let tb = unsafe { ffi::chap_time_base(ch) };
        if let Some(start) = tb.secs(unsafe { ffi::chap_start(ch) }) {
            let meta = unsafe { ffi::chap_metadata(ch) };
            info.chapters.push(Chapter {
                start: start.max(0.0),
                title: ffi::dict_tag(api, meta, c"title"),
            });
        }
    }
    info.chapters.sort_by(|a, b| a.start.total_cmp(&b.start));
    Some((info, meta))
}
