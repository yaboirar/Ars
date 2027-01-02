//! Pure-Rust subtitle cue extractor and SRT / WebVTT / ASS parser with optional word-level
//! splitting for native video-editor text layers (After Effects, etc.).
use std::path::Path;
use std::process::{Command, Stdio};

#[cfg(windows)]
use std::os::windows::process::CommandExt;
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = super::vram_cache::BACKGROUND_PROCESS_FLAGS;

#[derive(Clone, Debug, PartialEq)]
pub struct SubCue {
    pub start_secs: f64,
    pub end_secs: f64,
    pub text: String,
}

fn parse_ts(s: &str) -> Option<f64> {
    let s = s.trim().replace(',', ".");
    let parts: Vec<&str> = s.split(':').collect();
    match parts.len() {
        3 => {
            let h = parts[0].trim().parse::<f64>().ok()?;
            let m = parts[1].trim().parse::<f64>().ok()?;
            let sec = parts[2].trim().parse::<f64>().ok()?;
            Some(h * 3600.0 + m * 60.0 + sec)
        }
        2 => {
            let m = parts[0].trim().parse::<f64>().ok()?;
            let sec = parts[1].trim().parse::<f64>().ok()?;
            Some(m * 60.0 + sec)
        }
        _ => None,
    }
}

/// Strips HTML (`<i>`, `<b>`, `<font ...>`) and ASS (`{\an8}`, `{\i1}`) formatting tags.
pub fn strip_sub_tags(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut in_angle = false;
    let mut in_brace = false;
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '<' => in_angle = true,
            '>' if in_angle => in_angle = false,
            '{' => in_brace = true,
            '}' if in_brace => in_brace = false,
            '\\' if !in_angle && !in_brace => match chars.peek().copied() {
                Some('N' | 'n') => {
                    chars.next();
                    out.push('\n');
                }
                Some('h') => {
                    chars.next();
                    out.push(' ');
                }
                _ => out.push(c),
            },
            _ if !in_angle && !in_brace => out.push(c),
            _ => {}
        }
    }
    out.trim().to_owned()
}

pub const MAX_SUBTITLE_CUES: usize = 100_000;

pub fn parse_srt_or_vtt(content: &str) -> Vec<SubCue> {
    let clean = content.trim_start_matches('\u{FEFF}').replace("\r\n", "\n");
    let mut cues = Vec::new();
    for block in clean.split("\n\n") {
        if cues.len() >= MAX_SUBTITLE_CUES {
            break;
        }
        let lines: Vec<&str> = block
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .collect();
        if lines.is_empty() {
            continue;
        }
        let Some(arrow_idx) = lines.iter().position(|l| l.contains("-->")) else {
            continue;
        };
        let timing = lines[arrow_idx];
        let mut sides = timing.split("-->");
        let (Some(a), Some(b)) = (sides.next(), sides.next()) else {
            continue;
        };
        let end_tok = b.split_whitespace().next().unwrap_or(b);
        let (Some(start), Some(end)) = (parse_ts(a), parse_ts(end_tok)) else {
            continue;
        };
        if end <= start {
            continue;
        }
        let body = lines[arrow_idx + 1..].join("\n");
        let text = strip_sub_tags(&body);
        if !text.is_empty() {
            cues.push(SubCue {
                start_secs: start,
                end_secs: end,
                text,
            });
        }
    }
    cues
}

pub fn parse_ass(content: &str) -> Vec<SubCue> {
    let clean = content.trim_start_matches('\u{FEFF}').replace("\r\n", "\n");
    let mut cues = Vec::new();
    for line in clean.lines() {
        if cues.len() >= MAX_SUBTITLE_CUES {
            break;
        }
        let Some(rest) = line.strip_prefix("Dialogue:") else {
            continue;
        };
        // Standard ASS Dialogue has 9 comma-separated fields before Text (10th field may contain commas).
        let parts: Vec<&str> = rest.splitn(10, ',').collect();
        if parts.len() < 10 {
            continue;
        }
        let (Some(start), Some(end)) = (parse_ts(parts[1]), parse_ts(parts[2])) else {
            continue;
        };
        if end <= start {
            continue;
        }
        let text = strip_sub_tags(parts[9]);
        if !text.is_empty() {
            cues.push(SubCue {
                start_secs: start,
                end_secs: end,
                text,
            });
        }
    }
    cues
}

const MAX_SUBTITLE_BYTES: u64 = 32 * 1024 * 1024;

/// Decodes UTF-8, UTF-16LE BOM, UTF-16BE BOM, or Windows-1252/Latin-1 subtitle bytes safely.
fn decode_subtitle_bytes(bytes: &[u8]) -> String {
    if bytes.starts_with(&[0xFF, 0xFE]) {
        let u16s: Vec<u16> = bytes[2..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&c| u16::from_le_bytes(c))
            .collect();
        return String::from_utf16_lossy(&u16s);
    }
    if bytes.starts_with(&[0xFE, 0xFF]) {
        let u16s: Vec<u16> = bytes[2..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&c| u16::from_be_bytes(c))
            .collect();
        return String::from_utf16_lossy(&u16s);
    }
    match std::str::from_utf8(bytes) {
        Ok(s) => s.to_owned(),
        Err(_) => bytes.iter().map(|&b| b as char).collect(),
    }
}

pub fn parse_subtitle_file(path: &Path) -> Result<Vec<SubCue>, String> {
    let meta = std::fs::metadata(path).map_err(|e| format!("Could not read subtitle file: {e}"))?;
    if meta.len() > MAX_SUBTITLE_BYTES {
        return Err("Subtitle file is too large (> 32 MB).".into());
    }
    let bytes = std::fs::read(path).map_err(|e| format!("Could not read subtitle file: {e}"))?;
    let raw = decode_subtitle_bytes(&bytes);
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    let cues = match ext.as_str() {
        "ass" | "ssa" => parse_ass(&raw),
        _ => parse_srt_or_vtt(&raw),
    };
    if cues.is_empty() {
        Err("No subtitle cues found in file.".into())
    } else {
        Ok(cues)
    }
}

/// Extracts an embedded text subtitle track (`0:s:<sub_stream_idx>`) from a video file using FFmpeg.
/// When `range_secs` is `Some((start, end))`, FFmpeg seeks directly via the container index and
/// stops at `end` (reading ~2–5 MB instead of an entire 1 GB+ episode -> ~50–100 ms!).
pub fn extract_embedded_cues_range(
    ffmpeg: &Path,
    video: &Path,
    sub_stream_idx: usize,
    range_secs: Option<(f64, f64)>,
) -> Result<Vec<SubCue>, String> {
    let mut cmd = Command::new(ffmpeg);
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd.args([
        "-nostdin",
        "-v",
        "error",
        "-threads",
        "1",
        "-probesize",
        "2M",
        "-analyzeduration",
        "1M",
        "-protocol_whitelist",
        "file,pipe",
    ]);
    if let Some((start, end)) = range_secs {
        let s = start.max(0.0);
        let e = end.max(s + 0.1);
        cmd.args([
            "-ss",
            &format!("{s:.3}"),
            "-to",
            &format!("{e:.3}"),
            "-copyts",
        ]);
    }
    cmd.arg("-i").arg(super::ffmpeg::ffmpeg_file_arg(video));
    cmd.args([
        "-vn",
        "-an",
        "-dn",
        "-map",
        &format!("0:s:{sub_stream_idx}"),
        "-f",
        "srt",
        "pipe:1",
    ])
    .stdin(Stdio::null())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());

    let out = cmd
        .output()
        .map_err(|e| format!("Failed to run FFmpeg: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(if err.trim().is_empty() {
            "Subtitle track cannot be converted to text (image-based PGS/VobSub?).".into()
        } else {
            format!(
                "Subtitle extract failed: {}",
                err.lines().next().unwrap_or("")
            )
        });
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let cues = parse_srt_or_vtt(&text);
    if cues.is_empty() {
        if range_secs.is_some() {
            // Valid empty dialogue window (e.g. silent scene inside a cut); not an error.
            Ok(Vec::new())
        } else {
            Err("No text cues found in this subtitle track.".into())
        }
    } else {
        Ok(cues)
    }
}

/// Extracts an embedded text subtitle track (`0:s:<sub_stream_idx>`) from a video file using FFmpeg.
pub fn extract_embedded_cues(
    ffmpeg: &Path,
    video: &Path,
    sub_stream_idx: usize,
) -> Result<Vec<SubCue>, String> {
    extract_embedded_cues_range(ffmpeg, video, sub_stream_idx, None)
}

/// Splits line cues into per-word cues distributed proportionally by character weight so each
/// word becomes an individually editable native layer in After Effects.
pub fn split_cues_into_words(cues: &[SubCue]) -> Vec<SubCue> {
    let mut out = Vec::new();
    for cue in cues {
        let words: Vec<&str> = cue.text.split_whitespace().collect();
        if words.is_empty() {
            continue;
        }
        if words.len() == 1 {
            out.push(cue.clone());
            continue;
        }
        let total_dur = (cue.end_secs - cue.start_secs).max(0.05);
        let weights: Vec<f64> = words
            .iter()
            .map(|w| (w.chars().count().max(1) + 1) as f64)
            .collect();
        let sum_w: f64 = weights.iter().sum();
        let mut cursor = cue.start_secs;
        for (i, (&word, &w)) in words.iter().zip(weights.iter()).enumerate() {
            let end = if i + 1 == words.len() {
                cue.end_secs
            } else {
                cursor + total_dur * (w / sum_w)
            };
            out.push(SubCue {
                start_secs: cursor,
                end_secs: end.max(cursor + 0.04),
                text: word.to_owned(),
            });
            cursor = end;
        }
    }
    out
}

pub fn format_cue_time(secs: f64) -> String {
    let s = secs.max(0.0);
    let mins = (s / 60.0).floor() as u32;
    let rem = s - mins as f64 * 60.0;
    format!("{mins:02}:{rem:04.1}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_srt_and_splits_words() {
        let srt = "1\n00:00:01,000 --> 00:00:03,000\n<i>Hello world</i>\n\n2\n00:00:04,500 --> 00:00:06,000\n{\\an8}Second line\n";
        let cues = parse_srt_or_vtt(srt);
        assert_eq!(cues.len(), 2);
        assert_eq!(cues[0].text, "Hello world");
        assert_eq!(cues[1].text, "Second line");
        let words = split_cues_into_words(&cues);
        assert_eq!(words.len(), 4);
        assert_eq!(words[0].text, "Hello");
        assert_eq!(words[1].text, "world");
    }

    #[test]
    fn decodes_utf16le_bom_and_latin1_subtitles() {
        let text = "1\r\n00:00:01,000 --> 00:00:02,500\r\nCafé naïve\r\n";
        let mut utf16le = vec![0xFFu8, 0xFEu8];
        for u in text.encode_utf16() {
            utf16le.extend_from_slice(&u.to_le_bytes());
        }
        let parsed = parse_srt_or_vtt(&decode_subtitle_bytes(&utf16le));
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].text, "Café naïve");

        let latin1 = b"1\n00:00:01,000 --> 00:00:02,500\nCaf\xe9\n";
        let parsed_l1 = parse_srt_or_vtt(&decode_subtitle_bytes(latin1));
        assert_eq!(parsed_l1.len(), 1);
        assert_eq!(parsed_l1[0].text, "Café");
    }
}
