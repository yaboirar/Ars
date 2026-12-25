use super::{
    AdvisorySeverity, MediaProbe, RemuxAdvisory, RemuxPlan, StreamAction, StreamKind,
    TargetContainer, fs_safe,
};
use std::path::Path;

fn is_text_sub(codec: &str) -> bool {
    matches!(
        codec,
        "ass" | "ssa" | "subrip" | "srt" | "webvtt" | "text" | "mov_text"
    )
}

fn is_bitmap_sub(codec: &str) -> bool {
    matches!(
        codec,
        "hdmv_pgs_subtitle" | "dvd_subtitle" | "dvb_subtitle" | "xsub"
    )
}

/// The subtitles MKV has a name for. FFmpeg refuses the whole file for any other kind, such as the
/// teletext of a TV recording.
fn mkv_holds_subtitle(codec: &str) -> bool {
    is_text_sub(codec)
        || matches!(
            codec,
            "hdmv_pgs_subtitle"
                | "hdmv_text_subtitle"
                | "dvd_subtitle"
                | "dvb_subtitle"
                | "arib_caption"
        )
}

/// Containers built on the MP4 layout, which share subtitle and header handling.
pub(super) fn is_mp4_family(target: TargetContainer) -> bool {
    matches!(
        target,
        TargetContainer::Mp4
            | TargetContainer::M4v
            | TargetContainer::Mov
            | TargetContainer::ThreeGp
    )
}

/// The container a file extension already stands for, or `None` when Ars writes that
/// kind of video as MKV instead.
pub(super) fn container_for_ext(ext: &str) -> Option<TargetContainer> {
    Some(match ext.to_ascii_lowercase().as_str() {
        "mkv" => TargetContainer::Mkv,
        "mp4" => TargetContainer::Mp4,
        "m4v" => TargetContainer::M4v,
        "mov" => TargetContainer::Mov,
        "3gp" => TargetContainer::ThreeGp,
        "webm" => TargetContainer::WebM,
        "avi" | "divx" => TargetContainer::Avi,
        "flv" => TargetContainer::Flv,
        "wmv" | "asf" => TargetContainer::Wmv,
        "ts" => TargetContainer::Ts,
        "m2ts" | "mts" => TargetContainer::M2ts,
        "mpg" | "mpeg" | "mpe" => TargetContainer::Mpg,
        "ogv" => TargetContainer::Ogv,
        "mxf" => TargetContainer::Mxf,
        _ => return None,
    })
}

// The two tables below follow what FFmpeg really writes, not what each format allows on
// paper. Some pairs (HEVC in AVI, ProRes in WMV, VP9 in TS) finish without an error but
// leave a file that nothing can play.
fn can_hold_video(target: TargetContainer, codec: &str) -> bool {
    match target {
        TargetContainer::Mkv => true,
        TargetContainer::Mp4 | TargetContainer::M4v => !matches!(
            codec,
            "vp8"
                | "prores"
                | "dnxhd"
                | "theora"
                | "h263"
                | "flv1"
                | "wmv1"
                | "wmv2"
                | "wmv3"
                | "msmpeg4v1"
                | "msmpeg4v2"
                | "msmpeg4v3"
                | "dvvideo"
                | "cinepak"
                | "huffyuv"
                | "utvideo"
                | "rawvideo"
                | "cfhd"
                | "qtrle"
        ),
        TargetContainer::Mov => !matches!(codec, "vp8" | "vp9" | "av1"),
        TargetContainer::WebM => matches!(codec, "vp8" | "vp9" | "av1"),
        TargetContainer::Avi => !matches!(codec, "hevc" | "av1"),
        TargetContainer::Flv => matches!(codec, "h264" | "flv1" | "vp6" | "vp6f" | "vp6a"),
        TargetContainer::Wmv => !matches!(codec, "hevc" | "vvc" | "prores" | "dnxhd" | "qtrle"),
        TargetContainer::Ts | TargetContainer::M2ts => matches!(
            codec,
            "h264" | "hevc" | "vvc" | "mpeg1video" | "mpeg2video" | "mpeg4" | "vc1" | "dirac"
        ),
        TargetContainer::Mpg => matches!(codec, "mpeg1video" | "mpeg2video"),
        TargetContainer::Ogv => matches!(codec, "theora" | "vp8" | "dirac"),
        TargetContainer::ThreeGp => matches!(codec, "h264" | "mpeg4" | "h263"),
        TargetContainer::Mxf => matches!(
            codec,
            "h264" | "mpeg2video" | "prores" | "dnxhd" | "ffv1" | "jpeg2000" | "dvvideo"
        ),
    }
}

fn can_hold_audio(target: TargetContainer, codec: &str) -> bool {
    match target {
        TargetContainer::Mkv => codec != "adpcm_ima_qt",
        TargetContainer::Mp4 | TargetContainer::M4v => {
            !codec.starts_with("wma")
                && !codec.starts_with("adpcm_")
                && !matches!(
                    codec,
                    "amr_nb" | "amr_wb" | "pcm_u8" | "pcm_alaw" | "pcm_mulaw"
                )
        }
        TargetContainer::Mov => {
            !codec.starts_with("wma") && !matches!(codec, "flac" | "opus" | "truehd")
        }
        TargetContainer::WebM => matches!(codec, "opus" | "vorbis"),
        TargetContainer::Avi | TargetContainer::Wmv => {
            !matches!(codec, "opus" | "truehd" | "alac" | "pcm_s16be")
        }
        TargetContainer::Flv => matches!(
            codec,
            "aac" | "mp3" | "nellymoser" | "speex" | "pcm_s16le" | "pcm_s16be" | "adpcm_swf"
        ),
        TargetContainer::Ts | TargetContainer::M2ts => matches!(
            codec,
            "aac"
                | "aac_latm"
                | "mp1"
                | "mp2"
                | "mp3"
                | "ac3"
                | "eac3"
                | "dts"
                | "truehd"
                | "opus"
                | "pcm_bluray"
                | "s302m"
        ),
        TargetContainer::Mpg => {
            matches!(
                codec,
                "mp2" | "mp3" | "ac3" | "dts" | "pcm_s16be" | "pcm_dvd"
            )
        }
        TargetContainer::Ogv => matches!(codec, "vorbis" | "opus" | "flac"),
        TargetContainer::ThreeGp => matches!(codec, "aac" | "amr_nb" | "amr_wb"),
        TargetContainer::Mxf => matches!(codec, "pcm_s16le" | "pcm_s24le"),
    }
}

pub fn plan_remux(
    probe: &MediaProbe,
    target: TargetContainer,
    source: &Path,
    replace_original: bool,
) -> RemuxPlan {
    plan_remux_inner(probe, target, source, replace_original, None)
}

fn plan_remux_inner(
    probe: &MediaProbe,
    target: TargetContainer,
    source: &Path,
    replace_original: bool,
    reserved: Option<&mut std::collections::HashSet<String>>,
) -> RemuxPlan {
    let mut actions = Vec::with_capacity(probe.streams.len());
    let mut advisories: Vec<RemuxAdvisory> = Vec::new();
    let mut blocked = false;

    let mut dropped_covers = 0usize;
    let mut dropped_bitmap_subs = 0usize;
    let mut dropped_attachments = 0usize;
    let mut dropped_other_subs = 0usize;
    let mut converted_ass_subs = 0usize;
    let mut converted_text_subs = 0usize;
    let mut has_lossless_in_mp4 = false;
    let mut has_opus_in_mp4 = false;

    for s in &probe.streams {
        let codec = s.codec.to_ascii_lowercase();
        let action = match s.kind {
            StreamKind::Video if s.is_attached_pic => {
                if matches!(
                    target,
                    TargetContainer::Mkv | TargetContainer::Mp4 | TargetContainer::M4v
                ) {
                    StreamAction::Copy
                } else {
                    dropped_covers += 1;
                    StreamAction::Drop
                }
            }
            StreamKind::Video | StreamKind::Audio => {
                let (holds, what) = if s.kind == StreamKind::Video {
                    (can_hold_video(target, &codec), "video")
                } else {
                    (can_hold_audio(target, &codec), "audio")
                };
                if holds {
                    if s.kind == StreamKind::Audio
                        && matches!(target, TargetContainer::Mp4 | TargetContainer::M4v)
                    {
                        has_lossless_in_mp4 |= matches!(codec.as_str(), "flac" | "truehd");
                        has_opus_in_mp4 |= codec == "opus";
                    }
                    StreamAction::Copy
                } else {
                    blocked = true;
                    let other = if target == TargetContainer::Mkv {
                        TargetContainer::Mov
                    } else {
                        TargetContainer::Mkv
                    };
                    let advisory = RemuxAdvisory {
                        severity: AdvisorySeverity::Loss,
                        message: format!(
                            "{} can't hold this {what}. Try {}.",
                            target.label(),
                            other.label()
                        ),
                    };
                    if !advisories.contains(&advisory) {
                        advisories.push(advisory);
                    }
                    StreamAction::Drop
                }
            }
            StreamKind::Subtitle => match target {
                TargetContainer::Mkv => {
                    // MKV has no slot for the MP4 subtitle type, so those become SRT.
                    if matches!(codec.as_str(), "mov_text" | "text") {
                        StreamAction::ConvertSubtitle("srt")
                    } else if mkv_holds_subtitle(&codec) {
                        StreamAction::Copy
                    } else {
                        dropped_other_subs += 1;
                        StreamAction::Drop
                    }
                }
                _ if is_mp4_family(target) => {
                    if codec == "mov_text" {
                        StreamAction::Copy
                    } else if codec == "ass" || codec == "ssa" {
                        converted_ass_subs += 1;
                        StreamAction::ConvertSubtitle("mov_text")
                    } else if is_text_sub(&codec) {
                        converted_text_subs += 1;
                        StreamAction::ConvertSubtitle("mov_text")
                    } else if is_bitmap_sub(&codec) {
                        dropped_bitmap_subs += 1;
                        StreamAction::Drop
                    } else {
                        dropped_other_subs += 1;
                        StreamAction::Drop
                    }
                }
                TargetContainer::WebM if codec == "webvtt" => StreamAction::Copy,
                TargetContainer::WebM if is_text_sub(&codec) => {
                    converted_text_subs += 1;
                    StreamAction::ConvertSubtitle("webvtt")
                }
                TargetContainer::Ts | TargetContainer::M2ts
                    if codec == "dvb_subtitle" || codec == "hdmv_pgs_subtitle" =>
                {
                    StreamAction::Copy
                }
                _ => {
                    dropped_other_subs += 1;
                    StreamAction::Drop
                }
            },
            StreamKind::Attachment if target == TargetContainer::Mkv => StreamAction::Copy,
            StreamKind::Attachment => {
                dropped_attachments += 1;
                StreamAction::Drop
            }
            // GoPro motion and GPS data. Timecode and chapter tracks are left out on purpose:
            // FFmpeg writes those again by itself, and copying them makes it refuse the file.
            StreamKind::Data
                if codec == "gpmd"
                    && matches!(
                        target,
                        TargetContainer::Mp4 | TargetContainer::M4v | TargetContainer::Mov
                    ) =>
            {
                StreamAction::Copy
            }
            StreamKind::Data | StreamKind::Unknown => StreamAction::Drop,
        };
        actions.push((s.clone(), action));
    }

    if converted_ass_subs > 0 {
        advisories.push(RemuxAdvisory {
            severity: AdvisorySeverity::Warning,
            message: "Subtitles will become plain text.".into(),
        });
    }
    if converted_text_subs > 0 {
        advisories.push(RemuxAdvisory {
            severity: AdvisorySeverity::Info,
            message: format!("Subtitles will be adjusted for {}.", target.label()),
        });
    }
    if dropped_bitmap_subs > 0 {
        advisories.push(RemuxAdvisory {
            severity: AdvisorySeverity::Loss,
            message: "Picture subtitles will be skipped.".into(),
        });
    }
    if dropped_other_subs > 0 {
        advisories.push(RemuxAdvisory {
            severity: AdvisorySeverity::Loss,
            message: "Unsupported subtitles will be skipped.".into(),
        });
    }
    if dropped_attachments > 0 {
        advisories.push(RemuxAdvisory {
            severity: AdvisorySeverity::Loss,
            message: "Embedded fonts will be skipped.".into(),
        });
    }
    if dropped_covers > 0 {
        advisories.push(RemuxAdvisory {
            severity: AdvisorySeverity::Loss,
            message: "The cover picture will be skipped.".into(),
        });
    }
    if has_lossless_in_mp4 {
        advisories.push(RemuxAdvisory {
            severity: AdvisorySeverity::Warning,
            message: "Lossless audio may not play on older players.".into(),
        });
    }
    if has_opus_in_mp4 {
        advisories.push(RemuxAdvisory {
            severity: AdvisorySeverity::Warning,
            message: "Some older players may not play this audio.".into(),
        });
    }

    let same_ext = source
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case(target.ext()));
    let output_path = if let Some(reserved) = reserved {
        let parent = source.parent().unwrap_or_else(|| Path::new("."));
        let stem = source.file_stem().unwrap_or_default().to_string_lossy();
        let clean_ext = target.ext().trim_start_matches('.');
        if replace_original && same_ext {
            source.to_path_buf()
        } else {
            let mut pick = |cand: &Path| {
                let k = crate::engine::key(cand);
                if reserved.insert(k) {
                    Some(cand.to_path_buf())
                } else {
                    None
                }
            };
            let first = if replace_original && !same_ext {
                parent.join(format!("{stem}.{clean_ext}"))
            } else if same_ext {
                parent.join(format!("{stem} (converted).{clean_ext}"))
            } else {
                parent.join(format!("{stem}.{clean_ext}"))
            };
            if let Some(chosen) = pick(&first) {
                chosen
            } else {
                let mut found = None;
                for n in 1..10_000u32 {
                    let cand = if n == 1 && same_ext && !replace_original {
                        parent.join(format!("{stem} (converted 2).{clean_ext}"))
                    } else if n == 1 && !same_ext {
                        parent.join(format!("{stem} (converted).{clean_ext}"))
                    } else {
                        let num = if same_ext && !replace_original {
                            n + 1
                        } else {
                            n
                        };
                        parent.join(format!("{stem} (converted {num}).{clean_ext}"))
                    };
                    if let Some(chosen) = pick(&cand) {
                        found = Some(chosen);
                        break;
                    }
                }
                found.unwrap_or(first)
            }
        }
    } else if replace_original && !same_ext {
        let parent = source.parent().unwrap_or_else(|| Path::new("."));
        let stem = source.file_stem().unwrap_or_default().to_string_lossy();
        let direct = parent.join(format!("{stem}.{}", target.ext()));
        if std::fs::symlink_metadata(crate::engine::extended_path(&direct)).is_err() {
            direct
        } else {
            fs_safe::non_colliding_output_path(source, target.ext(), "converted").unwrap_or(direct)
        }
    } else if replace_original && same_ext {
        source.to_path_buf()
    } else {
        fs_safe::non_colliding_output_path(source, target.ext(), "converted")
            .unwrap_or_else(|_| source.with_extension(target.ext()))
    };

    RemuxPlan {
        target,
        output_path,
        stream_actions: actions,
        advisories,
        blocked,
    }
}

pub fn plan_remux_with_reserved(
    probe: &MediaProbe,
    target: TargetContainer,
    source: &Path,
    replace_original: bool,
    reserved: &mut std::collections::HashSet<String>,
) -> RemuxPlan {
    plan_remux_inner(probe, target, source, replace_original, Some(reserved))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::StreamInfo;
    use std::path::PathBuf;

    fn sample_anime_probe() -> MediaProbe {
        MediaProbe {
            path: PathBuf::from(r"C:\Shows\Frieren.mkv"),
            format_name: "matroska,webm".into(),
            duration_secs: Some(1440.0),
            size_bytes: 1_000_000,
            start_time_secs: Some(0.0),
            mp4_faststart: None,
            streams: vec![
                StreamInfo {
                    index: 0,
                    kind: StreamKind::Video,
                    codec: "hevc".into(),
                    language: None,
                    title: None,
                    width: Some(1920),
                    height: Some(1080),
                    channels: None,
                    fps: None,
                    pix_fmt: None,
                    sample_rate: None,
                    bit_rate: None,
                    is_attached_pic: false,
                    is_default: false,
                    is_forced: false,
                },
                StreamInfo {
                    index: 1,
                    kind: StreamKind::Audio,
                    codec: "flac".into(),
                    language: Some("jpn".into()),
                    title: Some("Japanese".into()),
                    width: None,
                    height: None,
                    channels: Some(2),
                    fps: None,
                    pix_fmt: None,
                    sample_rate: None,
                    bit_rate: None,
                    is_attached_pic: false,
                    is_default: true,
                    is_forced: false,
                },
                StreamInfo {
                    index: 2,
                    kind: StreamKind::Audio,
                    codec: "aac".into(),
                    language: Some("eng".into()),
                    title: Some("English".into()),
                    width: None,
                    height: None,
                    channels: Some(2),
                    fps: None,
                    pix_fmt: None,
                    sample_rate: None,
                    bit_rate: None,
                    is_attached_pic: false,
                    is_default: false,
                    is_forced: false,
                },
                StreamInfo {
                    index: 3,
                    kind: StreamKind::Subtitle,
                    codec: "ass".into(),
                    language: Some("eng".into()),
                    title: None,
                    width: None,
                    height: None,
                    channels: None,
                    fps: None,
                    pix_fmt: None,
                    sample_rate: None,
                    bit_rate: None,
                    is_attached_pic: false,
                    is_default: true,
                    is_forced: false,
                },
                StreamInfo {
                    index: 4,
                    kind: StreamKind::Subtitle,
                    codec: "hdmv_pgs_subtitle".into(),
                    language: Some("eng".into()),
                    title: None,
                    width: None,
                    height: None,
                    channels: None,
                    fps: None,
                    pix_fmt: None,
                    sample_rate: None,
                    bit_rate: None,
                    is_attached_pic: false,
                    is_default: false,
                    is_forced: false,
                },
                StreamInfo {
                    index: 5,
                    kind: StreamKind::Attachment,
                    codec: "ttf".into(),
                    language: None,
                    title: Some("font.ttf".into()),
                    width: None,
                    height: None,
                    channels: None,
                    fps: None,
                    pix_fmt: None,
                    sample_rate: None,
                    bit_rate: None,
                    is_attached_pic: false,
                    is_default: false,
                    is_forced: false,
                },
            ],
        }
    }

    #[test]
    fn anime_mkv_to_mp4_keeps_dual_audio_and_warns_accurately() {
        let probe = sample_anime_probe();
        let plan = plan_remux(&probe, TargetContainer::Mp4, &probe.path, false);
        assert!(!plan.blocked);
        // Both audio tracks preserved, including FLAC.
        assert_eq!(plan.stream_actions[1].1, StreamAction::Copy);
        assert_eq!(plan.stream_actions[2].1, StreamAction::Copy);
        // ASS converts to mov_text; PGS and font attachment drop.
        assert_eq!(
            plan.stream_actions[3].1,
            StreamAction::ConvertSubtitle("mov_text")
        );
        assert_eq!(plan.stream_actions[4].1, StreamAction::Drop);
        assert_eq!(plan.stream_actions[5].1, StreamAction::Drop);

        assert!(
            plan.advisories
                .iter()
                .any(|a| a.severity == AdvisorySeverity::Warning
                    && a.message.contains("Lossless audio")
                    && a.message.contains("players"))
        );
        assert!(
            plan.advisories.iter().any(
                |a| a.severity == AdvisorySeverity::Warning && a.message.contains("plain text")
            )
        );
        assert!(plan.advisories.iter().any(
            |a| a.severity == AdvisorySeverity::Loss && a.message.contains("Picture subtitles")
        ));
        assert!(
            plan.advisories
                .iter()
                .any(|a| a.severity == AdvisorySeverity::Loss && a.message.contains("fonts"))
        );
    }

    #[test]
    fn hevc_mkv_to_webm_is_blocked() {
        let probe = sample_anime_probe();
        let plan = plan_remux(&probe, TargetContainer::WebM, &probe.path, false);
        assert!(plan.blocked);
        assert_eq!(
            plan.advisories[0].message,
            "WebM can't hold this video. Try MKV."
        );
    }

    #[test]
    fn extra_containers_apply_compatibility_rules() {
        let probe = sample_anime_probe();
        let m4v = plan_remux(&probe, TargetContainer::M4v, &probe.path, false);
        assert!(!m4v.blocked);
        assert_eq!(m4v.stream_actions[1].1, StreamAction::Copy);
        assert_eq!(
            m4v.stream_actions[3].1,
            StreamAction::ConvertSubtitle("mov_text")
        );

        let avi = plan_remux(&probe, TargetContainer::Avi, &probe.path, false);
        // FFmpeg writes HEVC into AVI without an error, but nothing can play the result.
        assert!(avi.blocked);
        let mut h264 = sample_anime_probe();
        h264.streams[0].codec = "h264".into();
        let avi = plan_remux(&h264, TargetContainer::Avi, &h264.path, false);
        assert!(!avi.blocked);
        assert_eq!(avi.stream_actions[0].1, StreamAction::Copy);
        assert_eq!(avi.stream_actions[3].1, StreamAction::Drop);

        let mut av1 = sample_anime_probe();
        av1.streams[0].codec = "av1".into();
        let avi_av1 = plan_remux(&av1, TargetContainer::Avi, &av1.path, false);
        assert!(avi_av1.blocked);

        let flv = plan_remux(&probe, TargetContainer::Flv, &probe.path, false);
        assert!(flv.blocked);

        // The sample has a FLAC track, which TS files cannot carry.
        let m2ts = plan_remux(&probe, TargetContainer::M2ts, &probe.path, false);
        assert!(m2ts.blocked);
        let mut ac3 = sample_anime_probe();
        ac3.streams[1].codec = "ac3".into();
        let m2ts = plan_remux(&ac3, TargetContainer::M2ts, &ac3.path, false);
        assert!(!m2ts.blocked);
        assert_eq!(m2ts.stream_actions[4].1, StreamAction::Copy);

        let ogv = plan_remux(&probe, TargetContainer::Ogv, &probe.path, false);
        assert!(ogv.blocked);

        let mpg = plan_remux(&probe, TargetContainer::Mpg, &probe.path, false);
        assert!(mpg.blocked);

        let gp = plan_remux(&probe, TargetContainer::ThreeGp, &probe.path, false);
        assert!(gp.blocked);
    }

    #[test]
    fn mkv_converts_mp4_subtitles_and_leaves_out_data_tracks() {
        let mut probe = sample_anime_probe();
        probe.streams[3].codec = "mov_text".into();
        probe.streams[5].kind = StreamKind::Data;
        probe.streams[5].codec = "tmcd".into();
        let mkv = plan_remux(&probe, TargetContainer::Mkv, &probe.path, false);
        assert!(!mkv.blocked);
        assert_eq!(
            mkv.stream_actions[3].1,
            StreamAction::ConvertSubtitle("srt")
        );
        assert_eq!(mkv.stream_actions[4].1, StreamAction::Copy);
        assert_eq!(mkv.stream_actions[5].1, StreamAction::Drop);

        probe.streams[5].codec = "gpmd".into();
        let mov = plan_remux(&probe, TargetContainer::Mp4, &probe.path, false);
        assert_eq!(mov.stream_actions[5].1, StreamAction::Copy);
    }

    #[test]
    fn teletext_does_not_stop_a_tv_recording_from_becoming_an_mkv() {
        let mut probe = sample_anime_probe();
        let subtitle = probe
            .streams
            .iter_mut()
            .find(|s| s.kind == StreamKind::Subtitle);
        subtitle.unwrap().codec = "dvb_teletext".into();
        let plan = plan_remux(&probe, TargetContainer::Mkv, Path::new("a.ts"), false);
        assert!(!plan.blocked);
        let teletext = plan
            .stream_actions
            .iter()
            .find(|(s, _)| s.codec == "dvb_teletext");
        assert_eq!(teletext.unwrap().1, StreamAction::Drop);
        let skipped = "Unsupported subtitles will be skipped.";
        assert!(plan.advisories.iter().any(|a| a.message == skipped));
    }

    #[test]
    fn repeated_blocked_tracks_are_explained_once() {
        let mut probe = sample_anime_probe();
        probe.streams[1].codec = "aac".into();
        let webm = plan_remux(&probe, TargetContainer::WebM, &probe.path, false);
        let audio = "WebM can't hold this audio. Try MKV.";
        let said = webm.advisories.iter().filter(|a| a.message == audio);
        assert_eq!(said.count(), 1);
    }
}
