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

fn is_webm_video(codec: &str) -> bool {
    matches!(codec, "vp8" | "vp9" | "av1")
}

fn is_webm_audio(codec: &str) -> bool {
    matches!(codec, "opus" | "vorbis")
}

fn is_flv_video(codec: &str) -> bool {
    matches!(
        codec,
        "h264" | "flv1" | "vp6" | "vp6f" | "vp6a" | "h263" | "mpeg4"
    )
}

fn is_flv_audio(codec: &str) -> bool {
    matches!(
        codec,
        "aac" | "mp3" | "nellymoser" | "speex" | "pcm_s16le" | "pcm_s16be" | "adpcm_swf"
    )
}

fn is_mpg_video(codec: &str) -> bool {
    matches!(codec, "mpeg1video" | "mpeg2video")
}

fn is_mpg_audio(codec: &str) -> bool {
    matches!(codec, "mp2" | "mp3" | "ac3" | "pcm_s16be" | "pcm_dvd")
}

fn is_ogv_video(codec: &str) -> bool {
    matches!(codec, "theora" | "vp8" | "dirac")
}

fn is_ogv_audio(codec: &str) -> bool {
    matches!(codec, "vorbis" | "opus" | "flac")
}

fn is_3gp_video(codec: &str) -> bool {
    matches!(codec, "h264" | "mpeg4" | "h263")
}

fn is_3gp_audio(codec: &str) -> bool {
    matches!(codec, "aac" | "amr_nb" | "amr_wb")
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
    let mut advisories = Vec::new();
    let mut blocked = false;

    let mut dropped_bitmap_subs = 0usize;
    let mut dropped_attachments = 0usize;
    let mut dropped_other_subs = 0usize;
    let mut converted_ass_subs = 0usize;
    let mut converted_text_subs = 0usize;
    let mut has_flac_in_mp4 = false;
    let mut has_opus_in_mp4 = false;

    for s in &probe.streams {
        let codec = s.codec.to_ascii_lowercase();
        let action = match (target, s.kind) {
            (TargetContainer::Mkv, _) => StreamAction::Copy,
            (
                TargetContainer::Mp4 | TargetContainer::Mov | TargetContainer::M4v,
                StreamKind::Video,
            ) => StreamAction::Copy,
            (
                TargetContainer::Mp4 | TargetContainer::Mov | TargetContainer::M4v,
                StreamKind::Audio,
            ) => {
                if codec == "flac" {
                    has_flac_in_mp4 = true;
                } else if codec == "opus" {
                    has_opus_in_mp4 = true;
                }
                StreamAction::Copy
            }
            (
                TargetContainer::Mp4 | TargetContainer::Mov | TargetContainer::M4v,
                StreamKind::Subtitle,
            ) => {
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
            (
                TargetContainer::Mp4 | TargetContainer::Mov | TargetContainer::M4v,
                StreamKind::Attachment,
            ) => {
                dropped_attachments += 1;
                StreamAction::Drop
            }
            (
                TargetContainer::Mp4 | TargetContainer::Mov | TargetContainer::M4v,
                StreamKind::Data | StreamKind::Unknown,
            ) => StreamAction::Drop,
            (TargetContainer::WebM, StreamKind::Video) => {
                if s.is_attached_pic {
                    dropped_attachments += 1;
                    StreamAction::Drop
                } else if is_webm_video(&codec) {
                    StreamAction::Copy
                } else {
                    blocked = true;
                    advisories.push(RemuxAdvisory {
                        severity: AdvisorySeverity::Loss,
                        message: format!(
                            "WebM cannot hold {} video without re-encoding (needs VP8, VP9, or AV1).",
                            codec.to_uppercase()
                        ),
                    });
                    StreamAction::Drop
                }
            }
            (TargetContainer::WebM, StreamKind::Audio) => {
                if is_webm_audio(&codec) {
                    StreamAction::Copy
                } else {
                    blocked = true;
                    advisories.push(RemuxAdvisory {
                        severity: AdvisorySeverity::Loss,
                        message: format!(
                            "WebM cannot hold {} audio without re-encoding (needs Opus or Vorbis).",
                            codec.to_uppercase()
                        ),
                    });
                    StreamAction::Drop
                }
            }
            (TargetContainer::WebM, StreamKind::Subtitle) => {
                if codec == "webvtt" {
                    StreamAction::Copy
                } else if is_text_sub(&codec) {
                    converted_text_subs += 1;
                    StreamAction::ConvertSubtitle("webvtt")
                } else {
                    dropped_other_subs += 1;
                    StreamAction::Drop
                }
            }
            (TargetContainer::WebM, StreamKind::Attachment) => {
                dropped_attachments += 1;
                StreamAction::Drop
            }
            (TargetContainer::WebM, StreamKind::Data | StreamKind::Unknown) => StreamAction::Drop,
            (TargetContainer::Avi, StreamKind::Video) => {
                if s.is_attached_pic {
                    dropped_attachments += 1;
                    StreamAction::Drop
                } else if codec == "av1" {
                    blocked = true;
                    advisories.push(RemuxAdvisory {
                        severity: AdvisorySeverity::Loss,
                        message: "AVI cannot hold AV1 video without re-encoding.".into(),
                    });
                    StreamAction::Drop
                } else {
                    StreamAction::Copy
                }
            }
            (TargetContainer::Avi, StreamKind::Audio) => StreamAction::Copy,
            (TargetContainer::Avi, StreamKind::Subtitle) => {
                dropped_other_subs += 1;
                StreamAction::Drop
            }
            (TargetContainer::Avi, StreamKind::Attachment) => {
                dropped_attachments += 1;
                StreamAction::Drop
            }
            (TargetContainer::Avi, StreamKind::Data | StreamKind::Unknown) => StreamAction::Drop,
            (TargetContainer::Flv, StreamKind::Video) => {
                if s.is_attached_pic {
                    dropped_attachments += 1;
                    StreamAction::Drop
                } else if is_flv_video(&codec) {
                    StreamAction::Copy
                } else {
                    blocked = true;
                    advisories.push(RemuxAdvisory {
                        severity: AdvisorySeverity::Loss,
                        message: format!(
                            "FLV cannot hold {} video without re-encoding.",
                            codec.to_uppercase()
                        ),
                    });
                    StreamAction::Drop
                }
            }
            (TargetContainer::Flv, StreamKind::Audio) => {
                if is_flv_audio(&codec) {
                    StreamAction::Copy
                } else {
                    blocked = true;
                    advisories.push(RemuxAdvisory {
                        severity: AdvisorySeverity::Loss,
                        message: format!(
                            "FLV cannot hold {} audio without re-encoding.",
                            codec.to_uppercase()
                        ),
                    });
                    StreamAction::Drop
                }
            }
            (TargetContainer::Flv, StreamKind::Subtitle) => {
                dropped_other_subs += 1;
                StreamAction::Drop
            }
            (TargetContainer::Flv, StreamKind::Attachment) => {
                dropped_attachments += 1;
                StreamAction::Drop
            }
            (TargetContainer::Flv, StreamKind::Data | StreamKind::Unknown) => StreamAction::Drop,
            (TargetContainer::Wmv, StreamKind::Video) => {
                if s.is_attached_pic {
                    dropped_attachments += 1;
                    StreamAction::Drop
                } else {
                    StreamAction::Copy
                }
            }
            (TargetContainer::Wmv, StreamKind::Audio) => StreamAction::Copy,
            (TargetContainer::Wmv, StreamKind::Subtitle) => {
                dropped_other_subs += 1;
                StreamAction::Drop
            }
            (TargetContainer::Wmv, StreamKind::Attachment) => {
                dropped_attachments += 1;
                StreamAction::Drop
            }
            (TargetContainer::Wmv, StreamKind::Data | StreamKind::Unknown) => StreamAction::Drop,
            (TargetContainer::Ts | TargetContainer::M2ts, StreamKind::Video) => {
                if s.is_attached_pic {
                    dropped_attachments += 1;
                    StreamAction::Drop
                } else {
                    StreamAction::Copy
                }
            }
            (TargetContainer::Ts | TargetContainer::M2ts, StreamKind::Audio) => StreamAction::Copy,
            (TargetContainer::Ts | TargetContainer::M2ts, StreamKind::Subtitle) => {
                if codec == "dvb_subtitle" || codec == "hdmv_pgs_subtitle" {
                    StreamAction::Copy
                } else {
                    dropped_other_subs += 1;
                    StreamAction::Drop
                }
            }
            (TargetContainer::Ts | TargetContainer::M2ts, StreamKind::Attachment) => {
                dropped_attachments += 1;
                StreamAction::Drop
            }
            (
                TargetContainer::Ts | TargetContainer::M2ts,
                StreamKind::Data | StreamKind::Unknown,
            ) => StreamAction::Drop,
            (TargetContainer::Mpg, StreamKind::Video) => {
                if s.is_attached_pic {
                    dropped_attachments += 1;
                    StreamAction::Drop
                } else if is_mpg_video(&codec) {
                    StreamAction::Copy
                } else {
                    blocked = true;
                    advisories.push(RemuxAdvisory {
                        severity: AdvisorySeverity::Loss,
                        message: format!(
                            "MPG cannot hold {} video without re-encoding (needs MPEG-1 or MPEG-2).",
                            codec.to_uppercase()
                        ),
                    });
                    StreamAction::Drop
                }
            }
            (TargetContainer::Mpg, StreamKind::Audio) => {
                if is_mpg_audio(&codec) {
                    StreamAction::Copy
                } else {
                    blocked = true;
                    advisories.push(RemuxAdvisory {
                        severity: AdvisorySeverity::Loss,
                        message: format!(
                            "MPG cannot hold {} audio without re-encoding.",
                            codec.to_uppercase()
                        ),
                    });
                    StreamAction::Drop
                }
            }
            (TargetContainer::Mpg, StreamKind::Subtitle) => {
                dropped_other_subs += 1;
                StreamAction::Drop
            }
            (TargetContainer::Mpg, StreamKind::Attachment) => {
                dropped_attachments += 1;
                StreamAction::Drop
            }
            (TargetContainer::Mpg, StreamKind::Data | StreamKind::Unknown) => StreamAction::Drop,
            (TargetContainer::Ogv, StreamKind::Video) => {
                if s.is_attached_pic {
                    dropped_attachments += 1;
                    StreamAction::Drop
                } else if is_ogv_video(&codec) {
                    StreamAction::Copy
                } else {
                    blocked = true;
                    advisories.push(RemuxAdvisory {
                        severity: AdvisorySeverity::Loss,
                        message: format!(
                            "OGV cannot hold {} video without re-encoding (needs Theora, VP8, or Dirac).",
                            codec.to_uppercase()
                        ),
                    });
                    StreamAction::Drop
                }
            }
            (TargetContainer::Ogv, StreamKind::Audio) => {
                if is_ogv_audio(&codec) {
                    StreamAction::Copy
                } else {
                    blocked = true;
                    advisories.push(RemuxAdvisory {
                        severity: AdvisorySeverity::Loss,
                        message: format!(
                            "OGV cannot hold {} audio without re-encoding (needs Vorbis, Opus, or FLAC).",
                            codec.to_uppercase()
                        ),
                    });
                    StreamAction::Drop
                }
            }
            (TargetContainer::Ogv, StreamKind::Subtitle) => {
                dropped_other_subs += 1;
                StreamAction::Drop
            }
            (TargetContainer::Ogv, StreamKind::Attachment) => {
                dropped_attachments += 1;
                StreamAction::Drop
            }
            (TargetContainer::Ogv, StreamKind::Data | StreamKind::Unknown) => StreamAction::Drop,
            (TargetContainer::ThreeGp, StreamKind::Video) => {
                if s.is_attached_pic {
                    dropped_attachments += 1;
                    StreamAction::Drop
                } else if is_3gp_video(&codec) {
                    StreamAction::Copy
                } else {
                    blocked = true;
                    advisories.push(RemuxAdvisory {
                        severity: AdvisorySeverity::Loss,
                        message: format!(
                            "3GP cannot hold {} video without re-encoding (needs H.264, MPEG-4, or H.263).",
                            codec.to_uppercase()
                        ),
                    });
                    StreamAction::Drop
                }
            }
            (TargetContainer::ThreeGp, StreamKind::Audio) => {
                if is_3gp_audio(&codec) {
                    StreamAction::Copy
                } else {
                    blocked = true;
                    advisories.push(RemuxAdvisory {
                        severity: AdvisorySeverity::Loss,
                        message: format!(
                            "3GP cannot hold {} audio without re-encoding (needs AAC or AMR).",
                            codec.to_uppercase()
                        ),
                    });
                    StreamAction::Drop
                }
            }
            (TargetContainer::ThreeGp, StreamKind::Subtitle) => {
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
            (TargetContainer::ThreeGp, StreamKind::Attachment) => {
                dropped_attachments += 1;
                StreamAction::Drop
            }
            (TargetContainer::ThreeGp, StreamKind::Data | StreamKind::Unknown) => {
                StreamAction::Drop
            }
            (TargetContainer::Mxf, StreamKind::Video) => {
                if s.is_attached_pic {
                    dropped_attachments += 1;
                    StreamAction::Drop
                } else {
                    StreamAction::Copy
                }
            }
            (TargetContainer::Mxf, StreamKind::Audio) => StreamAction::Copy,
            (TargetContainer::Mxf, StreamKind::Subtitle) => {
                dropped_other_subs += 1;
                StreamAction::Drop
            }
            (TargetContainer::Mxf, StreamKind::Attachment) => {
                dropped_attachments += 1;
                StreamAction::Drop
            }
            (TargetContainer::Mxf, StreamKind::Data | StreamKind::Unknown) => StreamAction::Drop,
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
    if has_flac_in_mp4 {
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
                parent.join(format!("{stem} (remuxed).{clean_ext}"))
            } else {
                parent.join(format!("{stem}.{clean_ext}"))
            };
            if let Some(chosen) = pick(&first) {
                chosen
            } else {
                let mut found = None;
                for n in 1..10_000u32 {
                    let cand = if n == 1 && same_ext && !replace_original {
                        parent.join(format!("{stem} (remuxed 2).{clean_ext}"))
                    } else if n == 1 && !same_ext {
                        parent.join(format!("{stem} (remuxed).{clean_ext}"))
                    } else {
                        let num = if same_ext && !replace_original {
                            n + 1
                        } else {
                            n
                        };
                        parent.join(format!("{stem} (remuxed {num}).{clean_ext}"))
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
            fs_safe::non_colliding_output_path(source, target.ext(), "remuxed").unwrap_or(direct)
        }
    } else if replace_original && same_ext {
        source.to_path_buf()
    } else {
        fs_safe::non_colliding_output_path(source, target.ext(), "remuxed")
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
        assert!(plan.advisories.iter().any(|a| a.message.contains("VP8")));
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
        assert!(!avi.blocked);
        assert_eq!(avi.stream_actions[0].1, StreamAction::Copy);
        assert_eq!(avi.stream_actions[3].1, StreamAction::Drop);

        let mut av1 = sample_anime_probe();
        av1.streams[0].codec = "av1".into();
        let avi_av1 = plan_remux(&av1, TargetContainer::Avi, &av1.path, false);
        assert!(avi_av1.blocked);

        let flv = plan_remux(&probe, TargetContainer::Flv, &probe.path, false);
        assert!(flv.blocked);

        let m2ts = plan_remux(&probe, TargetContainer::M2ts, &probe.path, false);
        assert!(!m2ts.blocked);
        assert_eq!(m2ts.stream_actions[4].1, StreamAction::Copy);

        let ogv = plan_remux(&probe, TargetContainer::Ogv, &probe.path, false);
        assert!(ogv.blocked);

        let mpg = plan_remux(&probe, TargetContainer::Mpg, &probe.path, false);
        assert!(mpg.blocked);

        let gp = plan_remux(&probe, TargetContainer::ThreeGp, &probe.path, false);
        assert!(gp.blocked);
    }
}
