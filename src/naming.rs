//! Compile the user's episode or movie format once, then reuse it for each file.
use regex::Regex;
use std::fmt::Write;
use std::sync::LazyLock;

pub const DEFAULT_FORMAT: &str = "[Show] [S01E01]";

pub const DEFAULT_MOVIE_FORMAT: &str = "[Title] ([Year])";

pub const EPISODE_PRESETS: &[(&str, &str)] = &[
    ("Standard", "[Show] [S01E01]"),
    ("With title", "[Show] [S01E01] - [Title]"),
    ("Plex / Jellyfin", "[Show] - [S01E01] - [Title] [[Quality]]"),
    ("Anime", "[[Group]] [Show] - [E01] [[Quality]]"),
];

pub const MOVIE_PRESETS: &[(&str, &str)] = &[
    ("Standard", "[Title] ([Year])"),
    ("Detailed", "[Title] ([Year]) [[Quality] [Source]]"),
    ("Edition", "[Title] ([Year]) - [Edition]"),
    ("Simple", "[Title]"),
];

/// A made-up file name in the given style, for the list of styles.
pub fn style_example(format: &str, movie: bool, name: &str, title: &str) -> String {
    let original = format!("{name} - 02");
    let rules = StyleRules::default();
    let stem = if movie {
        MovieFormat::parse_with_rules(format, &rules)
            .map(|f| f.render_with_meta(name, &original, &MediaMeta::sample_movie()))
    } else {
        let meta = MediaMeta {
            group: "Group".into(),
            ..MediaMeta::sample_episode()
        };
        Format::parse_with_rules(format, &rules)
            .map(|f| f.render_with_meta(name, title, &original, 1, 2, &meta))
    };
    stem.map_or_else(|_| String::new(), |stem| format!("{stem}.mkv"))
}

pub const EPISODE_TAGS: &[(&str, &str)] = &[
    ("[Show]", "Show or anime name"),
    ("[S01E01]", "Season and episode (S01E09)"),
    ("[S01]", "Two-digit season (01)"),
    ("[S1]", "Season number (1)"),
    ("[E01]", "Two-digit episode (09)"),
    ("[E001]", "Three-digit episode (009)"),
    ("[E1]", "Episode number (9)"),
    ("[Title]", "Episode title"),
    ("[Year]", "Release year (2024)"),
    ("[Quality]", "Video quality (1080p, 4K)"),
    ("[Source]", "Video source (BluRay, WEB-DL)"),
    ("[Codec]", "Video codec (HEVC, x264, AV1)"),
    ("[Group]", "Release or fansub group"),
    ("[01]", "Batch counter (01, 02, 03)"),
    ("[Original]", "Original name (without file extension)"),
];

pub const MOVIE_TAGS: &[(&str, &str)] = &[
    ("[Title]", "Clean movie title"),
    ("[Year]", "Release year (2024)"),
    ("[Quality]", "Video quality (1080p, 4K)"),
    ("[Source]", "Video source (BluRay, WEB-DL)"),
    ("[Codec]", "Video codec (HEVC, x264, AV1)"),
    ("[Edition]", "Special edition (Director's Cut, Remastered)"),
    ("[Part]", "Multi-part label (Part 1, CD1)"),
    ("[Group]", "Release or fansub group"),
    ("[01]", "Batch counter (01, 02, 03)"),
    ("[Original]", "Original name (without file extension)"),
];

/// Rejects Windows-illegal symbols, ASCII/C1 control characters, and Unicode Bidi overrides.
pub fn has_invalid_filename_char(s: &str) -> bool {
    s.chars().any(is_invalid_filename_char)
}

pub fn is_invalid_filename_char(c: char) -> bool {
    c.is_control()
        || "<>:\"/\\|?*".contains(c)
        || matches!(
            c,
            '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{200E}' | '\u{200F}' | '\u{061C}'
        )
}

pub fn is_windows_reserved_stem(stem: &str) -> bool {
    let device = stem
        .split('.')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_uppercase();
    matches!(device.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || ["COM", "LPT"].iter().any(|prefix| {
            device.strip_prefix(prefix).is_some_and(|n| {
                matches!(
                    n,
                    "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
                )
            })
        })
}

/// Strips illegal Windows filename characters, control/Bidi chars, trailing dots/spaces,
/// and guards Windows reserved device names (`CON`, `NUL`, `COM1`, etc.).
pub fn sanitize_filename_stem(raw: &str) -> String {
    const MAX_STEM_BYTES: usize = 4096;
    let mut out = String::with_capacity(raw.len().min(MAX_STEM_BYTES));
    for c in raw.chars() {
        if is_invalid_filename_char(c) {
            continue;
        }
        if out.len() + c.len_utf8() > MAX_STEM_BYTES {
            break;
        }
        out.push(c);
    }
    let trimmed = out.trim().trim_end_matches(['.', ' ']);
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        return String::new();
    }
    let mut clean = trimmed.to_owned();
    if is_windows_reserved_stem(&clean) {
        clean.insert(0, '_');
    }
    clean
}

fn re(s: &str) -> Regex {
    Regex::new(s).expect("Built-in naming pattern")
}

#[derive(Default, Clone, Debug, PartialEq, Eq)]
pub struct MediaMeta {
    pub year: String,
    pub quality: String,
    pub source: String,
    pub codec: String,
    pub edition: String,
    pub part: String,
    pub group: String,
    pub counter: u32,
    /// The last episode of a file that holds several, as in S01E01-E02.
    pub last_episode: Option<u32>,
}

impl MediaMeta {
    pub fn extract(stem: &str, counter: u32) -> Self {
        static SEVERAL_RE: LazyLock<Regex> = LazyLock::new(|| {
            re(
                r"(?i)(?:^|[^a-z0-9])S\d{1,3}[ ._-]*E(\d{1,4})(?:[ ._]*-?[ ._]*E\d{1,4})*[ ._]*-?[ ._]*E(\d{1,4})(?:\D|$)",
            )
        });
        static YEAR_RE: LazyLock<Regex> =
            LazyLock::new(|| re(r"(?:^|[\s._\-\(\[])((?:19|20)\d{2})(?:$|[\s._\-\)\]])"));
        static QUALITY_RE: LazyLock<Regex> = LazyLock::new(|| {
            re(r"(?i)(?:^|[^a-z0-9])(2160p|4K|UHD|1080p|720p|576p|480p)(?:$|[^a-z0-9])")
        });
        static SOURCE_RE: LazyLock<Regex> = LazyLock::new(|| {
            re(
                r"(?i)(?:^|[^a-z0-9])(Blu-?Ray|BDRip|BRRip|REMUX|WEB-?DL|WEBRip|HDTV|DVDRip|DVD)(?:$|[^a-z0-9])",
            )
        });
        static CODEC_RE: LazyLock<Regex> = LazyLock::new(|| {
            re(
                r"(?i)(?:^|[^a-z0-9])(AV1|HEVC|x265|H\.?265|x264|H\.?264|VP9|XviD|10-?bit)(?:$|[^a-z0-9])",
            )
        });
        static EDITION_RE: LazyLock<Regex> = LazyLock::new(|| {
            re(
                r"(?i)(?:^|[^a-z0-9])(Director'?s[\s._-]*Cut|Extended(?:[\s._-]*Edition)?|Remastered|IMAX|Unrated|Uncut|Theatrical(?:[\s._-]*Cut)?|Final[\s._-]*Cut|Special[\s._-]*Edition|Anniversary[\s._-]*Edition)(?:$|[^a-z0-9])",
            )
        });
        static PART_RE: LazyLock<Regex> = LazyLock::new(|| {
            re(r"(?i)(?:^|[^a-z0-9])(Part|Pt\.?|CD|Disc|Disk)[\s._-]*(\d{1,2})(?:$|[^a-z0-9])")
        });
        static LEADING_GROUP_RE: LazyLock<Regex> = LazyLock::new(|| re(r"^\s*\[([^\]]+)\]"));
        static TRAILING_GROUP_RE: LazyLock<Regex> = LazyLock::new(|| {
            re(
                r"(?i)(?:^|[^a-z0-9])(?:2160p|4K|UHD|1080p|720p|576p|480p|Blu-?Ray|BDRip|BRRip|REMUX|WEB-?DL|WEBRip|HDTV|DVDRip|DVD|AV1|HEVC|x265|H\.?265|x264|H\.?264|VP9|XviD|10-?bit)[^\[\]\(\)]*-([A-Za-z0-9]{2,20})\s*$",
            )
        });
        static NON_GROUP_RES_RE: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)^\d{3,4}x\d{3,4}$"));
        static NON_GROUP_TOKEN_RE: LazyLock<Regex> = LazyLock::new(|| {
            re(
                r"(?i)^(?:2160p|4K|UHD|1080p|720p|576p|480p|Blu-?Ray|BDRip|BRRip|REMUX|WEB-?DL|WEBRip|HDTV|DVDRip|DVD|AV1|HEVC|x265|H\.?265|x264|H\.?264|VP9|XviD|10-?bit)$",
            )
        });

        let year = YEAR_RE
            .captures_iter(stem)
            .filter_map(|cap| cap.get(1))
            .find(|m| {
                if m.as_str() == "1920" {
                    !stem[m.end()..].starts_with(['x', 'X'])
                } else {
                    true
                }
            })
            .map(|m| m.as_str().to_owned())
            .unwrap_or_default();

        let quality = QUALITY_RE
            .captures(stem)
            .and_then(|c| c.get(1))
            .map(|m| {
                let s = m.as_str();
                if s.eq_ignore_ascii_case("4k") || s.eq_ignore_ascii_case("uhd") {
                    "4K".to_owned()
                } else {
                    s.to_ascii_lowercase()
                }
            })
            .unwrap_or_default();

        let source = SOURCE_RE
            .captures(stem)
            .and_then(|c| c.get(1))
            .map(|m| {
                let s = m.as_str();
                if s.eq_ignore_ascii_case("bluray") || s.eq_ignore_ascii_case("blu-ray") {
                    "BluRay"
                } else if s.eq_ignore_ascii_case("bdrip") {
                    "BDRip"
                } else if s.eq_ignore_ascii_case("brrip") {
                    "BRRip"
                } else if s.eq_ignore_ascii_case("remux") {
                    "REMUX"
                } else if s.eq_ignore_ascii_case("webdl") || s.eq_ignore_ascii_case("web-dl") {
                    "WEB-DL"
                } else if s.eq_ignore_ascii_case("webrip") {
                    "WEBRip"
                } else if s.eq_ignore_ascii_case("hdtv") {
                    "HDTV"
                } else if s.eq_ignore_ascii_case("dvdrip") {
                    "DVDRip"
                } else if s.eq_ignore_ascii_case("dvd") {
                    "DVD"
                } else {
                    s
                }
            })
            .map(str::to_owned)
            .unwrap_or_default();

        let codec = CODEC_RE
            .captures(stem)
            .and_then(|c| c.get(1))
            .map(|m| {
                let s = m.as_str();
                if s.eq_ignore_ascii_case("av1") {
                    "AV1"
                } else if s.eq_ignore_ascii_case("hevc") {
                    "HEVC"
                } else if s.eq_ignore_ascii_case("x265") {
                    "x265"
                } else if s.eq_ignore_ascii_case("h265") || s.eq_ignore_ascii_case("h.265") {
                    "H265"
                } else if s.eq_ignore_ascii_case("x264") {
                    "x264"
                } else if s.eq_ignore_ascii_case("h264") || s.eq_ignore_ascii_case("h.264") {
                    "H264"
                } else if s.eq_ignore_ascii_case("vp9") {
                    "VP9"
                } else if s.eq_ignore_ascii_case("xvid") {
                    "XviD"
                } else if s.eq_ignore_ascii_case("10bit") || s.eq_ignore_ascii_case("10-bit") {
                    "10bit"
                } else {
                    s
                }
            })
            .map(str::to_owned)
            .unwrap_or_default();

        let edition = EDITION_RE
            .captures(stem)
            .and_then(|c| c.get(1))
            .map(|m| normalize_edition(m.as_str()))
            .unwrap_or_default();

        let part = PART_RE
            .captures(stem)
            .and_then(|c| {
                let kind = c.get(1)?.as_str();
                let num: u32 = c.get(2)?.as_str().parse().ok()?;
                Some(
                    if kind.eq_ignore_ascii_case("part")
                        || kind.eq_ignore_ascii_case("pt")
                        || kind.eq_ignore_ascii_case("pt.")
                    {
                        format!("Part {num}")
                    } else if kind.eq_ignore_ascii_case("cd") {
                        format!("CD{num}")
                    } else if kind.eq_ignore_ascii_case("disc") || kind.eq_ignore_ascii_case("disk")
                    {
                        format!("Disc {num}")
                    } else {
                        return None;
                    },
                )
            })
            .unwrap_or_default();

        let leading_group = LEADING_GROUP_RE
            .captures(stem)
            .and_then(|c| c.get(1))
            .map(|m| m.as_str().trim())
            .filter(|g| {
                if g.is_empty() {
                    return false;
                }
                if g.contains(' ') && g.len() > 24 {
                    return false;
                }
                let is_crc = g.len() == 8 && g.bytes().all(|b| b.is_ascii_hexdigit());
                let is_year = g.len() == 4 && g.bytes().all(|b| b.is_ascii_digit());
                !(is_crc
                    || is_year
                    || NON_GROUP_RES_RE.is_match(g)
                    || NON_GROUP_TOKEN_RE.is_match(g))
            });

        let group = if let Some(g) = leading_group {
            g.to_owned()
        } else {
            TRAILING_GROUP_RE
                .captures(stem)
                .and_then(|c| c.get(1))
                .map(|m| m.as_str())
                .filter(|g| !g.bytes().all(|b| b.is_ascii_digit()))
                .unwrap_or_default()
                .to_owned()
        };

        let last_episode = SEVERAL_RE.captures(stem).and_then(|c| {
            let number = |i| c.get(i)?.as_str().parse::<u32>().ok();
            number(2).filter(|last| number(1).is_some_and(|first| *last > first))
        });

        Self {
            year,
            quality,
            source,
            codec,
            edition,
            part,
            group,
            counter,
            last_episode,
        }
    }

    pub fn sample_episode() -> Self {
        Self {
            year: "2023".into(),
            quality: "1080p".into(),
            source: "BluRay".into(),
            codec: "HEVC".into(),
            edition: String::new(),
            part: String::new(),
            group: "SubsPlease".into(),
            counter: 9,
            last_episode: None,
        }
    }

    pub fn sample_movie() -> Self {
        Self {
            year: "2001".into(),
            quality: "1080p".into(),
            source: "BluRay".into(),
            codec: "HEVC".into(),
            edition: "Remastered".into(),
            part: "Part 1".into(),
            group: "SubsPlease".into(),
            counter: 1,
            last_episode: None,
        }
    }
}

fn normalize_edition(raw: &str) -> String {
    raw.split(|c: char| c.is_whitespace() || "._-".contains(c))
        .filter(|w| !w.is_empty())
        .map(|w| {
            let lower = w.to_ascii_lowercase();
            if lower == "imax" {
                "IMAX".to_owned()
            } else if lower == "director's" || lower == "directors" {
                "Director's".to_owned()
            } else {
                let mut chars = lower.chars();
                match chars.next() {
                    Some(first) => {
                        let mut s = first.to_uppercase().to_string();
                        s.push_str(chars.as_str());
                        s
                    }
                    None => String::new(),
                }
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MetaField {
    Year,
    Quality,
    Source,
    Codec,
    Edition,
    Part,
    Group,
}

impl MetaField {
    fn get(self, meta: &MediaMeta) -> &str {
        match self {
            Self::Year => &meta.year,
            Self::Quality => &meta.quality,
            Self::Source => &meta.source,
            Self::Codec => &meta.codec,
            Self::Edition => &meta.edition,
            Self::Part => &meta.part,
            Self::Group => &meta.group,
        }
    }

    fn regex_pattern(self) -> &'static str {
        match self {
            Self::Year => r"(?:19|20)\d{2}",
            Self::Quality => r"(?:2160p|4K|1080p|720p|576p|480p)",
            Self::Source => r"(?:BluRay|BDRip|BRRip|REMUX|WEB-DL|WEBRip|HDTV|DVDRip|DVD)",
            Self::Codec => r"(?:AV1|HEVC|x265|H265|x264|H264|VP9|XviD|10bit)",
            Self::Edition => r"[^\[\]\(\)]+?",
            Self::Part => r"(?:Part|CD|Disc)\s*\d{1,2}",
            Self::Group => r"[^\[\]\(\)]+?",
        }
    }
}

fn is_episode_tag(token: &str) -> bool {
    matches!(
        token,
        "Show"
            | "Title"
            | "Original"
            | "S01E01"
            | "S01"
            | "S1"
            | "E01"
            | "E001"
            | "E1"
            | "Year"
            | "Quality"
            | "Source"
            | "Codec"
            | "Group"
            | "01"
            | "Series Name"
            | "Episode Name"
            | "Original Name"
            | "S"
            | "Season"
            | "E"
            | "Episode"
            | "SeaNum"
            | "EpsNum"
            | "Num"
            | "FixNum"
            | "Space"
    )
}

fn is_movie_tag(token: &str) -> bool {
    matches!(
        token,
        "Title"
            | "Original"
            | "Year"
            | "Quality"
            | "Source"
            | "Codec"
            | "Edition"
            | "Part"
            | "Group"
            | "01"
            | "Movie Name"
            | "Movie"
            | "Original Name"
            | "Num"
            | "FixNum"
            | "Space"
    )
}

/// Push literal text, splitting wrapper delimiters `(`, `)`, `[`, `]` out as separate
/// tokens so optional wrapper cleanup and regex generation stay uniform.
fn push_literal_text<T>(text: &str, mut push: impl FnMut(String) -> T) {
    let mut buf = String::new();
    for c in text.chars() {
        if matches!(c, '(' | ')' | '[' | ']') {
            if !buf.is_empty() {
                push(std::mem::take(&mut buf));
            }
            push(c.to_string());
        } else {
            buf.push(c);
        }
    }
    if !buf.is_empty() {
        push(buf);
    }
}

fn consume_literal<'a>(
    remaining: &'a str,
    pending_literal_close: &mut usize,
) -> Result<(&'a str, &'a str), String> {
    let mut end = 0;
    for (idx, ch) in remaining.char_indices() {
        match ch {
            '[' => {
                end = idx;
                return Ok((&remaining[..end], &remaining[end..]));
            }
            ']' => {
                if *pending_literal_close > 0 {
                    *pending_literal_close -= 1;
                    end = idx + ch.len_utf8();
                } else {
                    return Err("Every ] needs a [ before it.".into());
                }
            }
            _ => end = idx + ch.len_utf8(),
        }
    }
    Ok((&remaining[..end], &remaining[end..]))
}

#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TagSource {
    Show,
    Season,
    Episode,
    Title,
    Year,
    Quality,
    Source,
    Codec,
    Edition,
    Part,
    Group,
    Counter,
    Original,
    Regex,
}

#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextCase {
    Upper,
    Lower,
    Title,
}

#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct CustomTag {
    pub tag: String,
    pub description: String,
    pub source: TagSource,
    pub regex: Option<Regex>,
    pub group: usize,
    pub pad: Option<u8>,
    pub prefix: String,
    pub suffix: String,
    pub case: Option<TextCase>,
    pub fallback: String,
}

#[derive(Clone, Debug)]
pub struct ReplaceRule {
    pub find: String,
    pub with: String,
    pub regex: Option<Regex>,
}

#[derive(Clone, Debug, Default)]
pub struct StyleRules {
    pub tags: Vec<CustomTag>,
    pub replace: Vec<ReplaceRule>,
}

impl StyleRules {
    pub fn find_tag(&self, token: &str) -> Option<usize> {
        fn strip_brackets(s: &str) -> &str {
            s.trim_matches(['[', ']'])
        }
        self.tags
            .iter()
            .position(|t| strip_brackets(&t.tag) == token)
            .or_else(|| {
                self.tags
                    .iter()
                    .position(|t| strip_brackets(&t.tag).eq_ignore_ascii_case(token))
            })
    }
}

fn eval_custom_tag(
    tag: &CustomTag,
    show: &str,
    title: &str,
    original: &str,
    season: u32,
    episode: u32,
    meta: &MediaMeta,
) -> String {
    let fmt_num = |value: u32| -> String {
        let width = usize::from(tag.pad.unwrap_or(0));
        if width > 1 {
            format!("{value:0width$}")
        } else {
            value.to_string()
        }
    };
    let raw = match tag.source {
        TagSource::Show => show.to_owned(),
        TagSource::Season => fmt_num(season),
        TagSource::Episode => fmt_num(episode),
        TagSource::Title => title.to_owned(),
        TagSource::Year => meta.year.clone(),
        TagSource::Quality => meta.quality.clone(),
        TagSource::Source => meta.source.clone(),
        TagSource::Codec => meta.codec.clone(),
        TagSource::Edition => meta.edition.clone(),
        TagSource::Part => meta.part.clone(),
        TagSource::Group => meta.group.clone(),
        TagSource::Counter => fmt_num(meta.counter),
        TagSource::Original => original.to_owned(),
        TagSource::Regex => tag
            .regex
            .as_ref()
            .and_then(|re| re.captures(original))
            .and_then(|cap| cap.get(tag.group).or_else(|| cap.get(0)))
            .map(|m| m.as_str().to_owned())
            .unwrap_or_default(),
    };
    let mut val = if raw.trim().is_empty() {
        tag.fallback.clone()
    } else {
        raw
    };
    if val.is_empty() {
        return String::new();
    }
    if let Some(case) = tag.case {
        val = match case {
            TextCase::Upper => val.to_uppercase(),
            TextCase::Lower => val.to_lowercase(),
            TextCase::Title => normalize_edition(&val),
        };
    }
    format!("{}{}{}", tag.prefix, val, tag.suffix)
}

const MAX_REPLACE_OUTPUT_BYTES: usize = 4096;

fn truncate_on_char_boundary(mut s: String, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    s.truncate(end);
    s
}

fn replace_literal_bounded(haystack: &str, needle: &str, with: &str, max_bytes: usize) -> String {
    let mut out = String::with_capacity(haystack.len().min(max_bytes));
    let mut rest = haystack;
    while let Some(pos) = rest.find(needle) {
        let prefix = &rest[..pos];
        if out.len() + prefix.len() >= max_bytes {
            let avail = max_bytes - out.len();
            let mut end = avail;
            while end > 0 && !prefix.is_char_boundary(end) {
                end -= 1;
            }
            out.push_str(&prefix[..end]);
            return out;
        }
        out.push_str(prefix);
        if out.len() + with.len() > max_bytes {
            let avail = max_bytes - out.len();
            let mut end = avail;
            while end > 0 && !with.is_char_boundary(end) {
                end -= 1;
            }
            out.push_str(&with[..end]);
            return out;
        }
        out.push_str(with);
        rest = &rest[pos + needle.len()..];
    }
    if out.len() + rest.len() > max_bytes {
        let avail = max_bytes - out.len();
        let mut end = avail;
        while end > 0 && !rest.is_char_boundary(end) {
            end -= 1;
        }
        out.push_str(&rest[..end]);
    } else {
        out.push_str(rest);
    }
    out
}

fn replace_regex_bounded(haystack: &str, re: &Regex, with: &str, max_bytes: usize) -> String {
    let mut out = String::with_capacity(haystack.len().min(max_bytes));
    let mut last_end = 0usize;
    for caps in re.captures_iter(haystack) {
        let Some(m) = caps.get(0) else { continue };
        let prefix = &haystack[last_end..m.start()];
        if out.len() + prefix.len() >= max_bytes {
            let avail = max_bytes - out.len();
            let mut end = avail;
            while end > 0 && !prefix.is_char_boundary(end) {
                end -= 1;
            }
            out.push_str(&prefix[..end]);
            return out;
        }
        out.push_str(prefix);
        let mut expanded = String::new();
        caps.expand(with, &mut expanded);
        if out.len() + expanded.len() > max_bytes {
            let avail = max_bytes - out.len();
            let mut end = avail;
            while end > 0 && !expanded.is_char_boundary(end) {
                end -= 1;
            }
            out.push_str(&expanded[..end]);
            return out;
        }
        out.push_str(&expanded);
        last_end = m.end();
    }
    let tail = &haystack[last_end..];
    if out.len() + tail.len() > max_bytes {
        let avail = max_bytes - out.len();
        let mut end = avail;
        while end > 0 && !tail.is_char_boundary(end) {
            end -= 1;
        }
        out.push_str(&tail[..end]);
    } else {
        out.push_str(tail);
    }
    out
}

fn apply_replace_rules(mut value: String, rules: &[ReplaceRule]) -> String {
    value = truncate_on_char_boundary(value, MAX_REPLACE_OUTPUT_BYTES);
    for rule in rules {
        if let Some(re) = &rule.regex {
            value = replace_regex_bounded(&value, re, &rule.with, MAX_REPLACE_OUTPUT_BYTES);
        } else if !rule.find.is_empty() {
            value =
                replace_literal_bounded(&value, &rule.find, &rule.with, MAX_REPLACE_OUTPUT_BYTES);
        }
    }
    value
}

#[derive(Debug)]
enum MoviePart {
    Text(String),
    Name,
    OriginalName,
    Meta(MetaField),
    Counter(u8),
    Custom(usize),
}

#[derive(Debug)]
pub struct MovieFormat {
    parts: Vec<MoviePart>,
    custom_tags: Vec<CustomTag>,
    replace_rules: Vec<ReplaceRule>,
}

impl MovieFormat {
    #[cfg(test)]
    pub fn parse(pattern: &str) -> Result<Self, String> {
        Self::parse_with_rules(pattern, &StyleRules::default())
    }

    pub fn parse_with_rules(pattern: &str, rules: &StyleRules) -> Result<Self, String> {
        if pattern.len() > 512 {
            return Err("This style is too long.".into());
        }
        if has_invalid_filename_char(pattern) {
            return Err("This style has a character that file names can't have.".into());
        }
        let mut parts = Vec::new();
        let mut remaining = pattern;
        let mut has_name = false;
        let mut pending_literal_close = 0usize;
        while !remaining.is_empty() {
            if let Some(after_first) = remaining.strip_prefix("[[")
                && let Some(end) = after_first.find(']')
                && (is_movie_tag(&after_first[..end])
                    || rules.find_tag(&after_first[..end]).is_some())
            {
                parts.push(MoviePart::Text("[".into()));
                pending_literal_close += 1;
                remaining = &remaining[1..];
                continue;
            }
            if let Some(tail) = remaining.strip_prefix('[') {
                let end = tail.find(']').ok_or("Every [ needs a ] after it.")?;
                let token = &tail[..end];
                if let Some(idx) = rules.find_tag(token) {
                    if matches!(
                        rules.tags[idx].source,
                        TagSource::Title | TagSource::Show | TagSource::Original | TagSource::Regex
                    ) {
                        has_name = true;
                    }
                    parts.push(MoviePart::Custom(idx));
                } else {
                    match token {
                        "Title" | "Movie Name" => {
                            parts.push(MoviePart::Name);
                            has_name = true;
                        }
                        "Movie" => parts.push(MoviePart::Text("Movie".into())),
                        "Original" | "Original Name" => {
                            parts.push(MoviePart::OriginalName);
                            has_name = true;
                        }
                        "Year" => parts.push(MoviePart::Meta(MetaField::Year)),
                        "Quality" => parts.push(MoviePart::Meta(MetaField::Quality)),
                        "Source" => parts.push(MoviePart::Meta(MetaField::Source)),
                        "Codec" => parts.push(MoviePart::Meta(MetaField::Codec)),
                        "Edition" => parts.push(MoviePart::Meta(MetaField::Edition)),
                        "Part" => parts.push(MoviePart::Meta(MetaField::Part)),
                        "Group" => parts.push(MoviePart::Meta(MetaField::Group)),
                        "01" => parts.push(MoviePart::Counter(2)),
                        "Num" | "FixNum" => {}
                        "Space" => parts.push(MoviePart::Text(" ".into())),
                        _ => {
                            return Err(format!("There is no tag called [{token}]."));
                        }
                    }
                }
                remaining = &tail[end + 1..];
            } else {
                let (text, rest) = consume_literal(remaining, &mut pending_literal_close)?;
                push_literal_text(text, |chunk| parts.push(MoviePart::Text(chunk)));
                remaining = rest;
            }
        }
        if pending_literal_close > 0 {
            return Err("Every [ needs a ] after it.".into());
        }
        if !has_name {
            return Err("Include [Title] or [Original] so each movie keeps its title.".into());
        }
        Ok(Self {
            parts,
            custom_tags: rules.tags.clone(),
            replace_rules: rules.replace.clone(),
        })
    }

    #[cfg(test)]
    pub fn render(&self, name: &str) -> String {
        self.render_name(name, name)
    }

    pub fn uses_movie_name(&self) -> bool {
        self.parts.iter().any(|part| match part {
            MoviePart::Name => true,
            MoviePart::Custom(idx) => {
                matches!(
                    self.custom_tags[*idx].source,
                    TagSource::Title | TagSource::Show
                )
            }
            _ => false,
        })
    }

    pub fn uses_year(&self) -> bool {
        self.parts.iter().any(|part| match part {
            MoviePart::Meta(MetaField::Year) => true,
            MoviePart::Custom(idx) => matches!(self.custom_tags[*idx].source, TagSource::Year),
            _ => false,
        })
    }

    #[cfg(test)]
    pub fn render_name(&self, name: &str, original: &str) -> String {
        let meta = MediaMeta::extract(original, 1);
        self.render_with_meta(name, original, &meta)
    }

    pub fn render_with_meta(&self, name: &str, original: &str, meta: &MediaMeta) -> String {
        let uses_original = self
            .parts
            .iter()
            .any(|p| matches!(p, MoviePart::OriginalName));
        let mut output = String::new();
        let mut pending_sep: Option<&str> = None;
        for part in &self.parts {
            match part {
                MoviePart::Text(text) => {
                    if !uses_original && is_dash_separator(text) {
                        if let Some(prev) = pending_sep.replace(text.as_str()) {
                            output.push_str(prev);
                        }
                    } else {
                        if let Some(prev) = pending_sep.take() {
                            output.push_str(prev);
                        }
                        output.push_str(text);
                    }
                }
                MoviePart::Name => {
                    if let Some(prev) = pending_sep.take()
                        && !name.is_empty()
                    {
                        output.push_str(prev);
                    }
                    output.push_str(name);
                }
                MoviePart::OriginalName => {
                    if let Some(prev) = pending_sep.take() {
                        output.push_str(prev);
                    }
                    output.push_str(original);
                }
                MoviePart::Meta(field) => {
                    let value = field.get(meta);
                    if !value.is_empty() {
                        if let Some(prev) = pending_sep.take() {
                            output.push_str(prev);
                        }
                        output.push_str(value);
                    } else if !uses_original {
                        pending_sep = None;
                    }
                }
                MoviePart::Counter(width) => {
                    if let Some(prev) = pending_sep.take() {
                        output.push_str(prev);
                    }
                    let width = usize::from(*width);
                    let _ = write!(output, "{:0width$}", meta.counter);
                }
                MoviePart::Custom(idx) => {
                    let tag = &self.custom_tags[*idx];
                    let value = eval_custom_tag(tag, "", name, original, 0, 0, meta);
                    if !value.is_empty() {
                        if let Some(prev) = pending_sep.take() {
                            output.push_str(prev);
                        }
                        output.push_str(&value);
                    } else if !uses_original {
                        pending_sep = None;
                    }
                }
            }
        }
        let cleaned = if uses_original {
            output.trim().to_owned()
        } else {
            clean_formatted(&output)
        };
        let final_raw = if self.replace_rules.is_empty() {
            cleaned
        } else {
            let replaced = apply_replace_rules(cleaned, &self.replace_rules);
            if uses_original {
                replaced.trim().to_owned()
            } else {
                clean_formatted(&replaced)
            }
        };
        sanitize_filename_stem(&final_raw)
    }
}

/// Preserve filenames from saved formats created before explicit number tokens.
/// Old tokens are accepted here only for migration, never by the format editor.
pub fn migrate_legacy(pattern: &str) -> String {
    if [
        "[Num]",
        "[FixNum]",
        "[SeaNum]",
        "[EpsNum]",
        "[Series Name]",
        "[Episode Name]",
        "[Original Name]",
        "[Show]",
        "[Title]",
        "[Original]",
        "[S01E01]",
        "[E01]",
        "[E001]",
        "[E1]",
    ]
    .iter()
    .any(|token| pattern.contains(token))
    {
        return pattern.to_owned();
    }
    let mut output = String::new();
    let mut remaining = pattern;
    while let Some(start) = remaining.find('[') {
        output.push_str(&remaining[..start]);
        let tail = &remaining[start + 1..];
        let Some(end) = tail.find(']') else {
            output.push_str(&remaining[start..]);
            return output;
        };
        let token = &tail[..end];
        remaining = &tail[end + 1..];
        match token {
            "S" | "Season" | "E" | "Episode" => {
                let season = token == "S" || token == "Season";
                let fix = if season { "[FixSea]" } else { "[FixEps]" };
                output.push_str(&format!("[{token}]"));
                if let Some(rest) = remaining.strip_prefix(fix) {
                    output.push_str("[FixNum]");
                    remaining = rest;
                } else {
                    output.push_str("[Num]");
                }
                output.push_str(if season { "[SeaNum]" } else { "[EpsNum]" });
            }
            "FixSea" => output.push_str("[FixNum][SeaNum]"),
            "FixEps" => output.push_str("[FixNum][EpsNum]"),
            _ => output.push_str(&format!("[{token}]")),
        }
    }
    output.push_str(remaining);
    output
}

#[derive(Debug)]
enum Part {
    Text(String),
    Season(&'static str, u8),
    Episode(&'static str, u8),
    SeriesName,
    EpisodeName,
    OriginalName,
    Meta(MetaField),
    Counter(u8),
    Custom(usize),
}

#[derive(Debug)]
pub struct Format {
    parts: Vec<Part>,
    matcher: Regex,
    season_groups: Vec<usize>,
    episode_groups: Vec<usize>,
    title_group: Option<usize>,
    custom_tags: Vec<CustomTag>,
    replace_rules: Vec<ReplaceRule>,
}

impl Format {
    #[cfg(test)]
    pub fn parse(pattern: &str) -> Result<Self, String> {
        Self::parse_with_rules(pattern, &StyleRules::default())
    }

    pub fn parse_with_rules(pattern: &str, rules: &StyleRules) -> Result<Self, String> {
        if pattern.len() > 512 {
            return Err("This style is too long.".into());
        }
        if has_invalid_filename_char(pattern) {
            return Err("This style has a character that file names can't have.".into());
        }
        let mut parts = Vec::new();
        let mut remaining = pattern;
        let mut padded: Option<u8> = None;
        let mut pending_literal_close = 0usize;
        while !remaining.is_empty() {
            if let Some(after_first) = remaining.strip_prefix("[[")
                && let Some(end) = after_first.find(']')
                && (is_episode_tag(&after_first[..end])
                    || rules.find_tag(&after_first[..end]).is_some())
            {
                parts.push(Part::Text("[".into()));
                pending_literal_close += 1;
                remaining = &remaining[1..];
                continue;
            }
            if let Some(tail) = remaining.strip_prefix('[') {
                let end = tail.find(']').ok_or("Every [ needs a ] after it.")?;
                let token = &tail[..end];
                if let Some(idx) = rules.find_tag(token) {
                    parts.push(Part::Custom(idx));
                } else {
                    match token {
                        "Show" | "Series Name" => parts.push(Part::SeriesName),
                        "Title" | "Episode Name" => parts.push(Part::EpisodeName),
                        "Original" | "Original Name" => parts.push(Part::OriginalName),
                        "S01E01" => {
                            parts.push(Part::Season("S", 2));
                            parts.push(Part::Episode("E", 2));
                        }
                        "S01" => parts.push(Part::Season("", 2)),
                        "S1" => parts.push(Part::Season("", 1)),
                        "E01" => parts.push(Part::Episode("", 2)),
                        "E001" => parts.push(Part::Episode("", 3)),
                        "E1" => parts.push(Part::Episode("", 1)),
                        "Year" => parts.push(Part::Meta(MetaField::Year)),
                        "Quality" => parts.push(Part::Meta(MetaField::Quality)),
                        "Source" => parts.push(Part::Meta(MetaField::Source)),
                        "Codec" => parts.push(Part::Meta(MetaField::Codec)),
                        "Group" => parts.push(Part::Meta(MetaField::Group)),
                        "01" => parts.push(Part::Counter(2)),
                        "S" | "Season" | "E" | "Episode" => parts.push(Part::Text(token.into())),
                        "Space" => parts.push(Part::Text(" ".into())),
                        "Num" => padded = Some(2),
                        "FixNum" => padded = Some(1),
                        "SeaNum" | "EpsNum" => {
                            let width = padded
                                .ok_or_else(|| format!("There is no tag called [{token}]."))?;
                            parts.push(if token == "SeaNum" {
                                Part::Season("", width)
                            } else {
                                Part::Episode("", width)
                            });
                        }
                        _ => {
                            return Err(format!("There is no tag called [{token}]."));
                        }
                    }
                }
                remaining = &tail[end + 1..];
            } else {
                let (text, rest) = consume_literal(remaining, &mut pending_literal_close)?;
                push_literal_text(text, |chunk| parts.push(Part::Text(chunk)));
                remaining = rest;
            }
        }
        if pending_literal_close > 0 {
            return Err("Every [ needs a ] after it.".into());
        }
        if !parts.iter().any(|p| match p {
            Part::Episode(..) | Part::EpisodeName | Part::OriginalName | Part::Counter(..) => true,
            Part::Custom(idx) => matches!(
                rules.tags[*idx].source,
                TagSource::Episode
                    | TagSource::Title
                    | TagSource::Original
                    | TagSource::Counter
                    | TagSource::Regex
            ),
            _ => false,
        }) {
            return Err(
                "Add [E01], [S01E01], [Title], [Original], or [01] to identify each episode."
                    .into(),
            );
        }
        let mut preceding_number = false;
        for part in &parts {
            match part {
                Part::Text(text) => {
                    if text.chars().any(|c| !c.is_ascii_digit()) {
                        preceding_number = false;
                    }
                }
                Part::Season(label, _) | Part::Episode(label, _) => {
                    if label.is_empty() && preceding_number {
                        return Err(
                            "Separate season and episode numbers with text or [Space].".into()
                        );
                    }
                    preceding_number = true;
                }
                Part::SeriesName
                | Part::EpisodeName
                | Part::OriginalName
                | Part::Meta(_)
                | Part::Counter(_) => {
                    preceding_number = false;
                }
                Part::Custom(idx) => {
                    preceding_number = matches!(
                        rules.tags[*idx].source,
                        TagSource::Season | TagSource::Episode
                    ) && rules.tags[*idx].prefix.is_empty()
                        && rules.tags[*idx].suffix.is_empty();
                }
            }
        }
        let wildcards = parts
            .iter()
            .filter(|p| matches!(p, Part::SeriesName | Part::EpisodeName | Part::OriginalName))
            .count();
        if wildcards > 8 {
            return Err("This style uses names too often.".into());
        }

        let (expression, season_groups, episode_groups, title_group, anchored) =
            build_episode_regex(&parts);
        let pattern_re = if anchored {
            format!("^{}$", expression.trim())
        } else {
            format!("(?:^| ){}$", expression.trim())
        };
        let matcher = Regex::new(&pattern_re).map_err(|_| "This style is too long.".to_owned())?;
        Ok(Self {
            parts,
            matcher,
            season_groups,
            episode_groups,
            title_group,
            custom_tags: rules.tags.clone(),
            replace_rules: rules.replace.clone(),
        })
    }

    /// Recognize previously renamed files so refresh keeps their season intact.
    pub fn detect(&self, name: &str) -> Option<(Option<u32>, u32)> {
        let captures = self.matcher.captures(name)?;
        let read = |groups: &[usize]| -> Option<u32> {
            let mut value = None;
            for group in groups {
                let n = captures.get(*group)?.as_str().parse::<u32>().ok()?;
                if value.is_some_and(|previous| previous != n) {
                    return None;
                }
                value = Some(n);
            }
            value
        };
        let season = if self.season_groups.is_empty() {
            None
        } else {
            Some(read(&self.season_groups)?)
        };
        Some((season, read(&self.episode_groups)?))
    }

    #[cfg(test)]
    pub fn render(&self, season: u32, episode: u32) -> String {
        self.render_name("", "", "", season, episode)
    }

    pub fn uses_series_name(&self) -> bool {
        self.parts.iter().any(|p| match p {
            Part::SeriesName => true,
            Part::Custom(idx) => matches!(self.custom_tags[*idx].source, TagSource::Show),
            _ => false,
        })
    }

    pub fn uses_episode_number(&self) -> bool {
        !self.episode_groups.is_empty()
            || self.parts.iter().any(|p| {
                matches!(p, Part::Custom(idx) if matches!(self.custom_tags[*idx].source, TagSource::Episode))
            })
    }

    pub fn uses_episode_name(&self) -> bool {
        self.title_group.is_some()
            || self.parts.iter().any(|p| {
                matches!(p, Part::Custom(idx) if matches!(self.custom_tags[*idx].source, TagSource::Title))
            })
    }

    pub fn episode_name<'a>(&self, name: &'a str) -> Option<&'a str> {
        self.matcher
            .captures(name)?
            .get(self.title_group?)
            .map(|m| m.as_str().trim())
            .filter(|name| !name.is_empty())
    }

    pub fn render_name(
        &self,
        series: &str,
        title: &str,
        original: &str,
        season: u32,
        episode: u32,
    ) -> String {
        let meta = MediaMeta::extract(original, 1);
        self.render_with_meta(series, title, original, season, episode, &meta)
    }

    pub fn render_with_meta(
        &self,
        series: &str,
        title: &str,
        original: &str,
        season: u32,
        episode: u32,
        meta: &MediaMeta,
    ) -> String {
        let uses_original = self.parts.iter().any(|p| matches!(p, Part::OriginalName));
        let mut output = String::new();
        let mut pending_sep: Option<&str> = None;
        for part in &self.parts {
            match part {
                Part::Text(text) => {
                    if !uses_original && is_dash_separator(text) {
                        if let Some(prev) = pending_sep.replace(text.as_str()) {
                            output.push_str(prev);
                        }
                    } else {
                        if let Some(prev) = pending_sep.take() {
                            output.push_str(prev);
                        }
                        output.push_str(text);
                    }
                }
                Part::SeriesName => {
                    if let Some(prev) = pending_sep.take()
                        && !series.is_empty()
                    {
                        output.push_str(prev);
                    }
                    output.push_str(series);
                }
                Part::EpisodeName => {
                    if !title.is_empty() {
                        if let Some(prev) = pending_sep.take() {
                            output.push_str(prev);
                        }
                        output.push_str(title);
                    } else if !uses_original {
                        pending_sep = None;
                    }
                }
                Part::OriginalName => {
                    if let Some(prev) = pending_sep.take() {
                        output.push_str(prev);
                    }
                    output.push_str(original);
                }
                Part::Meta(field) => {
                    let value = field.get(meta);
                    if !value.is_empty() {
                        if let Some(prev) = pending_sep.take() {
                            output.push_str(prev);
                        }
                        output.push_str(value);
                    } else if !uses_original {
                        pending_sep = None;
                    }
                }
                Part::Counter(width) => {
                    if let Some(prev) = pending_sep.take() {
                        output.push_str(prev);
                    }
                    let width = usize::from(*width);
                    let _ = write!(output, "{:0width$}", meta.counter);
                }
                Part::Season(label, width) | Part::Episode(label, width) => {
                    if let Some(prev) = pending_sep.take() {
                        output.push_str(prev);
                    }
                    let value = if matches!(part, Part::Season(..)) {
                        season
                    } else {
                        episode
                    };
                    output.push_str(label);
                    let width = usize::from(*width);
                    let _ = write!(output, "{value:0width$}");
                    let last = meta.last_episode.filter(|last| *last > episode);
                    if let Some(last) = last.filter(|_| matches!(part, Part::Episode(..))) {
                        let _ = write!(output, "-{label}{last:0width$}");
                    }
                }
                Part::Custom(idx) => {
                    let tag = &self.custom_tags[*idx];
                    let value =
                        eval_custom_tag(tag, series, title, original, season, episode, meta);
                    if !value.is_empty() {
                        if let Some(prev) = pending_sep.take() {
                            output.push_str(prev);
                        }
                        output.push_str(&value);
                    } else if !uses_original {
                        pending_sep = None;
                    }
                }
            }
        }
        let cleaned = if uses_original {
            output.trim().to_owned()
        } else {
            clean_formatted(&output)
        };
        let final_raw = if self.replace_rules.is_empty() {
            cleaned
        } else {
            let replaced = apply_replace_rules(cleaned, &self.replace_rules);
            if uses_original {
                replaced.trim().to_owned()
            } else {
                clean_formatted(&replaced)
            }
        };
        sanitize_filename_stem(&final_raw)
    }
}

fn build_episode_regex(parts: &[Part]) -> (String, Vec<usize>, Vec<usize>, Option<usize>, bool) {
    let mut expression = String::new();
    let mut season_groups = Vec::new();
    let mut episode_groups = Vec::new();
    let mut group = 0;
    let mut title_group = None;
    let mut i = 0;

    while i < parts.len() {
        // Optional metadata wrapper like [[Quality]], [[Quality] [Source]], or ([Year]).
        if let Part::Text(open) = &parts[i]
            && (open == "[" || open == "(")
        {
            let close = if open == "[" { "]" } else { ")" };
            if let Some(rel_end) = parts[i + 1..]
                .iter()
                .position(|p| matches!(p, Part::Text(t) if t == close))
            {
                let end = i + 1 + rel_end;
                let inner = &parts[i + 1..end];
                let only_meta_and_text = !inner.is_empty()
                    && inner.iter().any(|p| matches!(p, Part::Meta(_)))
                    && inner
                        .iter()
                        .all(|p| matches!(p, Part::Meta(_) | Part::Text(_)));
                if only_meta_and_text {
                    expression.push_str("(?:");
                    expression.push_str(&regex::escape(open));
                    for item in inner {
                        match item {
                            Part::Text(t) => expression.push_str(&separator_regex(t)),
                            Part::Meta(field) => expression.push_str(field.regex_pattern()),
                            _ => {}
                        }
                    }
                    expression.push_str(&regex::escape(close));
                    expression.push_str(")?");
                    i = end + 1;
                    continue;
                }
            }
        }

        // Optional separator immediately followed by EpisodeName or Meta.
        if let Part::Text(text) = &parts[i]
            && (text.trim().is_empty() || is_dash_separator(text))
            && let Some(next) = parts.get(i + 1)
        {
            match next {
                Part::EpisodeName => {
                    expression.push_str("(?:");
                    expression.push_str(&separator_regex(text));
                    expression.push_str("(.*?))?");
                    group += 1;
                    title_group.get_or_insert(group);
                    i += 2;
                    continue;
                }
                Part::Meta(field) => {
                    expression.push_str("(?:");
                    expression.push_str(&separator_regex(text));
                    expression.push_str(field.regex_pattern());
                    expression.push_str(")?");
                    i += 2;
                    continue;
                }
                _ => {}
            }
        }

        match &parts[i] {
            Part::Text(text) => expression.push_str(&separator_regex(text)),
            Part::SeriesName | Part::OriginalName => expression.push_str("(?:.+?)"),
            Part::EpisodeName => {
                expression.push_str("(.*?)");
                group += 1;
                title_group.get_or_insert(group);
            }
            Part::Meta(field) => {
                expression.push_str("(?:");
                expression.push_str(field.regex_pattern());
                expression.push_str(")?");
            }
            Part::Counter(_) => expression.push_str("[0-9]{1,10}"),
            Part::Custom(_) => expression.push_str("(?:.*?)"),
            Part::Season(label, _) | Part::Episode(label, _) => {
                expression.push_str(&regex::escape(label));
                expression.push_str("([0-9]{1,10})");
                group += 1;
                if matches!(parts[i], Part::Season(..)) {
                    season_groups.push(group);
                } else {
                    episode_groups.push(group);
                }
            }
        }
        i += 1;
    }

    let starts_with_meta_wrapper = matches!(
        (parts.first(), parts.get(1)),
        (Some(Part::Text(t)), Some(Part::Meta(_))) if t == "[" || t == "("
    );
    let anchored = starts_with_meta_wrapper
        || matches!(
            parts.first(),
            Some(Part::SeriesName | Part::OriginalName | Part::EpisodeName)
        );
    (
        expression,
        season_groups,
        episode_groups,
        title_group,
        anchored,
    )
}

fn is_dash_separator(text: &str) -> bool {
    text.trim() == "-"
        && (text.starts_with(char::is_whitespace) || text.ends_with(char::is_whitespace))
}

fn separator_regex(text: &str) -> String {
    if text.trim().is_empty() {
        r"\s*".to_owned()
    } else if is_dash_separator(text) {
        r"\s*-\s*".to_owned()
    } else {
        regex::escape(text)
    }
}

fn clean_spaces(output: &str) -> String {
    let mut clean = String::with_capacity(output.len());
    for word in output.split_whitespace() {
        if !clean.is_empty() {
            clean.push(' ');
        }
        clean.push_str(word);
    }
    clean
}

fn tighten_wrappers(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if matches!(c, '(' | '[' | '{') {
            out.push(c);
            while chars.peek().is_some_and(|nc| nc.is_whitespace()) {
                chars.next();
            }
        } else if matches!(c, ')' | ']' | '}') {
            while out.ends_with(char::is_whitespace) {
                out.pop();
            }
            out.push(c);
        } else {
            out.push(c);
        }
    }
    out
}

fn strip_empty_wrappers(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if matches!(c, '(' | '[' | '{') {
            let close = match c {
                '(' => ')',
                '[' => ']',
                _ => '}',
            };
            let look = chars.clone();
            let mut only_ws = true;
            let mut matched = false;
            let mut consumed = 0usize;
            for nc in look {
                consumed += 1;
                if nc == close {
                    matched = true;
                    break;
                }
                if !nc.is_whitespace() {
                    only_ws = false;
                    break;
                }
            }
            if matched && only_ws {
                for _ in 0..consumed {
                    chars.next();
                }
                continue;
            }
        }
        out.push(c);
    }
    out
}

fn clean_formatted(output: &str) -> String {
    let mut s = tighten_wrappers(output);
    loop {
        let next = strip_empty_wrappers(&s);
        if next == s {
            break;
        }
        s = next;
    }
    let mut collapsed = clean_spaces(&s);
    while collapsed.contains(" - - ") {
        collapsed = collapsed.replace(" - - ", " - ");
    }
    let mut trimmed = collapsed.as_str();
    loop {
        let prev = trimmed;
        trimmed = trimmed.trim();
        if let Some(rest) = trimmed.strip_prefix("- ") {
            trimmed = rest;
        } else if let Some(rest) = trimmed.strip_prefix('-')
            && (rest.is_empty() || rest.starts_with(' '))
        {
            trimmed = rest;
        }
        if let Some(rest) = trimmed.strip_suffix(" -") {
            trimmed = rest;
        } else if let Some(rest) = trimmed.strip_suffix('-')
            && (rest.is_empty() || rest.ends_with(' '))
        {
            trimmed = rest;
        }
        if trimmed == prev {
            break;
        }
    }
    trimmed.to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn complete_names_title_capture_and_original_names() {
        let format =
            Format::parse("[Series Name][Space][Num][S][SeaNum][E][EpsNum][Space][Episode Name]")
                .unwrap();
        let result = format.render_name("Tamako Market", "She's the Cute Girl", "raw", 1, 9);
        assert_eq!(result, "Tamako Market S01E09 She's the Cute Girl");
        assert_eq!(format.detect(&result), Some((Some(1), 9)));
        assert_eq!(format.episode_name(&result), Some("She's the Cute Girl"));
        assert_eq!(
            format.render_name("Tamako Market", "", "raw", 1, 9),
            "Tamako Market S01E09"
        );
        assert_eq!(format.detect("Tamako Market S01E09"), Some((Some(1), 9)));
        assert_eq!(
            Format::parse("[Num][Episode][Space][EpsNum]")
                .unwrap()
                .render_name("Not added", "", "raw", 1, 9),
            "Episode 09"
        );
        assert_eq!(
            Format::parse("[Original Name]").unwrap().render_name(
                "",
                "",
                "Original  recording",
                1,
                9
            ),
            "Original  recording"
        );
        assert_eq!(
            Format::parse("[Original]")
                .unwrap()
                .render_name("", "", "Original  recording", 1, 9),
            "Original  recording"
        );
        assert_eq!(
            MovieFormat::parse("[Original Name]")
                .unwrap()
                .render_name("clean", "Original  movie"),
            "Original  movie"
        );
    }

    #[test]
    fn saved_legacy_formats_keep_their_output() {
        for (old, output) in [
            ("[S][E]", "S01E09"),
            ("[S][FixSea][Space][E][FixEps]", "S1 E9"),
            ("[FixEps]", "9"),
        ] {
            let converted = migrate_legacy(old);
            assert!(!converted.contains("[FixSea]") && !converted.contains("[FixEps]"));
            assert_eq!(Format::parse(&converted).unwrap().render(1, 9), output);
        }
        assert_eq!(migrate_legacy(DEFAULT_FORMAT), DEFAULT_FORMAT);
    }

    #[test]
    fn requested_formats_and_literal_text() {
        for (pattern, expected) in [
            ("[Num][S][SeaNum][E][EpsNum]", "S01E09"),
            ("[FixNum][S][SeaNum][Space][E][EpsNum]", "S1 E9"),
            (
                "[Num][Season][Space][SeaNum][Space][Episode][Space][EpsNum]",
                "Season 01 Episode 09",
            ),
            ("[S][FixNum][SeaNum][Space][E][Num][EpsNum]", "S1 E09"),
            ("[Num][E][EpsNum]", "E09"),
            ("[FixNum][EpsNum]", "9"),
            (
                "[FixNum]Part [SeaNum] - Episode [EpsNum]",
                "Part 1 - Episode 9",
            ),
            (
                "[Num][Season][Space][Episode][Space][EpsNum]",
                "Season Episode 09",
            ),
            ("[S01E01]", "S01E09"),
            ("[S01]-[E01]", "01-09"),
            ("[S1]x[E001]", "1x009"),
            ("[E1]", "9"),
        ] {
            let format = Format::parse(pattern).unwrap();
            assert_eq!(format.render(1, 9), expected, "{pattern}");
            assert_eq!(format.detect(&format!("Show {expected}")).unwrap().1, 9);
        }
        assert_eq!(
            Format::parse(DEFAULT_FORMAT).unwrap().render(12, 123),
            "S12E123"
        );
    }

    #[test]
    fn presets_and_tag_lists_all_parse() {
        for (label, pattern) in EPISODE_PRESETS {
            assert!(
                Format::parse(pattern).is_ok(),
                "episode preset {label} failed: {pattern}"
            );
        }
        for (label, pattern) in MOVIE_PRESETS {
            assert!(
                MovieFormat::parse(pattern).is_ok(),
                "movie preset {label} failed: {pattern}"
            );
        }
        for (tag, _) in EPISODE_TAGS {
            assert!(is_episode_tag(&tag[1..tag.len() - 1]), "tag {tag}");
        }
        for (tag, _) in MOVIE_TAGS {
            assert!(is_movie_tag(&tag[1..tag.len() - 1]), "tag {tag}");
        }
    }

    #[test]
    fn new_episode_tokens_double_brackets_and_detect_round_trip() {
        let meta = MediaMeta::sample_episode();
        let plex = Format::parse("[Show] - [S01E01] - [Title] [[Quality]]").unwrap();
        let full = plex.render_with_meta("Frieren", "Beyond Journey's End", "raw", 1, 9, &meta);
        assert_eq!(full, "Frieren - S01E09 - Beyond Journey's End [1080p]");
        assert_eq!(plex.detect(&full), Some((Some(1), 9)));
        assert_eq!(plex.episode_name(&full), Some("Beyond Journey's End"));

        let no_title = plex.render_with_meta("Frieren", "", "raw", 1, 9, &meta);
        assert_eq!(no_title, "Frieren - S01E09 [1080p]");
        assert_eq!(plex.detect(&no_title), Some((Some(1), 9)));
        assert_eq!(plex.episode_name(&no_title), None);

        let no_meta = plex.render_with_meta("Frieren", "Pilot", "raw", 1, 9, &MediaMeta::default());
        assert_eq!(no_meta, "Frieren - S01E09 - Pilot");
        assert_eq!(plex.detect(&no_meta), Some((Some(1), 9)));
        assert_eq!(plex.episode_name(&no_meta), Some("Pilot"));

        let bare = plex.render_with_meta("Frieren", "", "raw", 1, 9, &MediaMeta::default());
        assert_eq!(bare, "Frieren - S01E09");
        assert_eq!(plex.detect(&bare), Some((Some(1), 9)));

        let anime = Format::parse("[[Group]] [Show] - [E01] [[Quality]]").unwrap();
        let rendered = anime.render_with_meta("Frieren", "", "raw", 1, 9, &meta);
        assert_eq!(rendered, "[SubsPlease] Frieren - 09 [1080p]");
        assert_eq!(anime.detect(&rendered), Some((None, 9)));
        let no_group_no_q =
            anime.render_with_meta("Frieren", "", "raw", 1, 9, &MediaMeta::default());
        assert_eq!(no_group_no_q, "Frieren - 09");
        assert_eq!(anime.detect(&no_group_no_q), Some((None, 9)));

        let counter_fmt = Format::parse("[Show] [01]").unwrap();
        assert_eq!(
            counter_fmt.render_with_meta("Clip", "", "raw", 1, 0, &meta),
            "Clip 09"
        );
        let year_fmt = Format::parse("[Show] ([Year]) [S01E01] [[Source] [Codec]]").unwrap();
        assert_eq!(
            year_fmt.render_with_meta("Frieren", "", "raw", 1, 9, &meta),
            "Frieren (2023) S01E09 [BluRay HEVC]"
        );
        assert_eq!(
            year_fmt.render_with_meta("Frieren", "", "raw", 1, 9, &MediaMeta::default()),
            "Frieren S01E09"
        );
    }

    #[test]
    fn clean_formatted_handles_empty_wrappers_and_dangling_separators() {
        assert_eq!(
            clean_formatted("Spirited Away (2001) - "),
            "Spirited Away (2001)"
        );
        assert_eq!(clean_formatted("Frieren () [1080p]"), "Frieren [1080p]");
        assert_eq!(clean_formatted("Show [ ] { } ( )"), "Show");
        assert_eq!(clean_formatted(" - Show - "), "Show");
        assert_eq!(clean_formatted("Show - - End"), "Show - End");
        assert_eq!(clean_formatted("Movie [ 1080p ]"), "Movie [1080p]");
    }

    #[test]
    fn media_meta_extracts_all_fields() {
        let ep = MediaMeta::extract("[SubsPlease] Frieren - 09 (1080p) [A1B2C3D4]", 9);
        assert_eq!(ep.group, "SubsPlease");
        assert_eq!(ep.quality, "1080p");
        assert_eq!(ep.counter, 9);

        let crc_only = MediaMeta::extract("[A1B2C3D4] Show - 01", 1);
        assert_eq!(crc_only.group, "");

        let movie = MediaMeta::extract(
            "Dune.2021.2160p.WEB-DL.H.265.Extended.Edition.Part.1-FLUX",
            1,
        );
        assert_eq!(movie.year, "2021");
        assert_eq!(movie.quality, "2160p");
        assert_eq!(movie.source, "WEB-DL");
        assert_eq!(movie.codec, "H265");
        assert_eq!(movie.edition, "Extended Edition");
        assert_eq!(movie.part, "Part 1");
        assert_eq!(movie.group, "FLUX");

        let res_not_year = MediaMeta::extract("Show 1920x1080 4K Blu-Ray x264", 2);
        assert_eq!(res_not_year.year, "");
        assert_eq!(res_not_year.quality, "4K");
        assert_eq!(res_not_year.source, "BluRay");
        assert_eq!(res_not_year.codec, "x264");

        let uhd = MediaMeta::extract("Movie (1999) UHD REMUX HEVC Director's Cut CD02", 3);
        assert_eq!(uhd.year, "1999");
        assert_eq!(uhd.quality, "4K");
        assert_eq!(uhd.source, "REMUX");
        assert_eq!(uhd.codec, "HEVC");
        assert_eq!(uhd.edition, "Director's Cut");
        assert_eq!(uhd.part, "CD2");

        let imax = MediaMeta::extract("Interstellar 2014 imax 10-bit Disk_1", 1);
        assert_eq!(imax.edition, "IMAX");
        assert_eq!(imax.codec, "10bit");
        assert_eq!(imax.part, "Disc 1");

        let skip_q_group = MediaMeta::extract("[1080p] Movie 2001 BluRay-SPARKS", 1);
        assert_eq!(skip_q_group.group, "SPARKS");

        let long_bracket = MediaMeta::extract("[This is a very long bracket note] Movie 2001", 1);
        assert_eq!(long_bracket.group, "");

        let numeric_suffix = MediaMeta::extract("[Moozzi2] Show S3 - 23 (BD 1920x1080 Flac)-23", 1);
        assert_eq!(numeric_suffix.group, "Moozzi2");

        let trailing_digits_no_group = MediaMeta::extract("Show 1080p-23", 1);
        assert_eq!(trailing_digits_no_group.group, "");
    }

    #[test]
    fn invalid_formats_fail_before_renaming() {
        for pattern in [
            "",
            "[S]",
            "[Unknown]",
            "[E",
            "E]",
            "[E]/file",
            "[E]:bad",
            "[E]\n",
            "[E]\u{007F}",
            "[E]\u{202E}mkv",
            "[Num][SeaNum][EpsNum]",
            "[S01][E01]",
            "[EpsNum]",
            "[S][SeaNum][E][EpsNum]",
            "[Num][EpsNum][FixSea]",
            "[Num][EpsNum][FixEps]",
            "[[Quality]",
            "[Show] [E01] ]",
            "[[Unknown]] [E01]",
        ] {
            assert!(Format::parse(pattern).is_err(), "{pattern}");
        }
    }
}

#[cfg(test)]
mod movie_tests {
    use super::*;

    #[test]
    fn episode_and_movie_indexes_are_strictly_separate() {
        for index in ["[Movie Name]", "[Movie]", "[Edition]", "[Part]"] {
            assert!(Format::parse(&format!("{DEFAULT_FORMAT}{index}")).is_err());
        }
        for index in [
            "[Show]",
            "[S01E01]",
            "[S01]",
            "[S1]",
            "[E01]",
            "[E001]",
            "[E1]",
            "[S]",
            "[E]",
            "[Season]",
            "[Episode]",
            "[SeaNum]",
            "[EpsNum]",
            "[Series Name]",
            "[Episode Name]",
        ] {
            assert!(MovieFormat::parse(&format!("[Title]{index}")).is_err());
        }
        assert!(Format::parse("[Num][EpsNum][Space]").is_ok());
        assert!(MovieFormat::parse("[Movie Name][Space][Movie]").is_ok());
    }

    #[test]
    fn movie_tokens_and_windows_filename_validation() {
        let meta = MediaMeta::sample_movie();
        assert_eq!(
            MovieFormat::parse(DEFAULT_MOVIE_FORMAT)
                .unwrap()
                .render_with_meta("Spirited Away", "raw", &meta),
            "Spirited Away (2001)"
        );
        assert_eq!(
            MovieFormat::parse(DEFAULT_MOVIE_FORMAT)
                .unwrap()
                .render("Example"),
            "Example"
        );
        assert_eq!(
            MovieFormat::parse("[Title] ([Year]) [[Quality] [Source]]")
                .unwrap()
                .render_with_meta("Spirited Away", "raw", &meta),
            "Spirited Away (2001) [1080p BluRay]"
        );
        assert_eq!(
            MovieFormat::parse("[Title] ([Year]) - [Edition]")
                .unwrap()
                .render_with_meta(
                    "Spirited Away",
                    "raw",
                    &MediaMeta {
                        year: "2001".into(),
                        ..Default::default()
                    }
                ),
            "Spirited Away (2001)"
        );
        assert_eq!(
            MovieFormat::parse("[Title] ([Year]) - [Edition] - [Part] [[Group] [Codec]] [01]")
                .unwrap()
                .render_with_meta("Spirited Away", "raw", &meta),
            "Spirited Away (2001) - Remastered - Part 1 [SubsPlease HEVC] 01"
        );
        assert_eq!(
            MovieFormat::parse("[Movie Name]")
                .unwrap()
                .render("Example"),
            "Example"
        );
        assert_eq!(
            MovieFormat::parse("[Movie][Space]-[Space][Movie Name]")
                .unwrap()
                .render("Example"),
            "Movie - Example"
        );
        for invalid in [
            "[Movie]",
            "[Movie Name",
            "[Movie Name]/[Movie]",
            "[EpsNum]",
            "[Movie Name]?",
            "[Movie Name]\u{202E}",
            "[[Quality] [Title]",
            "[Title] ]",
        ] {
            assert!(MovieFormat::parse(invalid).is_err(), "{invalid}");
        }
    }

    #[test]
    fn custom_tags_and_replace_rules_work_for_episodes_and_movies() {
        let ep_rules = StyleRules {
            tags: vec![
                CustomTag {
                    tag: "[title]".into(),
                    description: "Show title uppercase".into(),
                    source: TagSource::Show,
                    regex: None,
                    group: 0,
                    pad: None,
                    prefix: String::new(),
                    suffix: String::new(),
                    case: Some(TextCase::Upper),
                    fallback: String::new(),
                },
                CustomTag {
                    tag: "[ep]".into(),
                    description: "Padded episode".into(),
                    source: TagSource::Episode,
                    regex: None,
                    group: 0,
                    pad: Some(2),
                    prefix: "EP".into(),
                    suffix: String::new(),
                    case: None,
                    fallback: String::new(),
                },
                CustomTag {
                    tag: "[crc]".into(),
                    description: "CRC tag".into(),
                    source: TagSource::Regex,
                    regex: Some(Regex::new(r"\[([0-9A-Fa-f]{8})\]").unwrap()),
                    group: 1,
                    pad: None,
                    prefix: "[".into(),
                    suffix: "]".into(),
                    case: Some(TextCase::Upper),
                    fallback: String::new(),
                },
            ],
            replace: vec![ReplaceRule {
                find: " ".into(),
                with: ".".into(),
                regex: None,
            }],
        };
        let f = Format::parse_with_rules("[title] - [ep] [crc]", &ep_rules).unwrap();
        assert!(f.uses_series_name());
        assert!(f.uses_episode_number());
        let meta = MediaMeta::extract("Frieren - 05 [abcd1234]", 1);
        assert_eq!(
            f.render_with_meta("Frieren", "", "Frieren - 05 [abcd1234]", 1, 5, &meta),
            "FRIEREN.-.EP05.[ABCD1234]"
        );

        let mv_rules = StyleRules {
            tags: vec![CustomTag {
                tag: "[film]".into(),
                description: "Film title".into(),
                source: TagSource::Title,
                regex: None,
                group: 0,
                pad: None,
                prefix: String::new(),
                suffix: String::new(),
                case: Some(TextCase::Title),
                fallback: String::new(),
            }],
            replace: vec![ReplaceRule {
                find: String::new(),
                with: " ".into(),
                regex: Some(Regex::new(r"[-_]+").unwrap()),
            }],
        };
        let mf = MovieFormat::parse_with_rules("[film] ([Year])", &mv_rules).unwrap();
        assert!(mf.uses_movie_name());
        assert!(mf.uses_year());
        let mmeta = MediaMeta::extract("spirited_away (2001)", 1);
        assert_eq!(
            mf.render_with_meta("spirited-away", "spirited_away (2001)", &mmeta),
            "Spirited Away (2001)"
        );
    }

    #[test]
    fn replace_expansion_dos_is_capped_and_custom_tags_are_sanitized() {
        // 32 doubling rules would blow up 1 byte -> 4 GiB without per-step capping.
        let rules = StyleRules {
            tags: Vec::new(),
            replace: (0..32)
                .map(|_| ReplaceRule {
                    find: "a".into(),
                    with: "aa".into(),
                    regex: None,
                })
                .collect(),
        };
        let fmt = MovieFormat::parse_with_rules("[Title]", &rules).unwrap();
        let out = fmt.render_with_meta("aaaa", "aaaa", &MediaMeta::default());
        assert!(out.len() <= MAX_REPLACE_OUTPUT_BYTES);
        assert!(!out.is_empty());

        // Regex replacement expansion DoS is also capped on UTF-8 char boundaries.
        let re_rules = StyleRules {
            tags: Vec::new(),
            replace: (0..32)
                .map(|_| ReplaceRule {
                    find: String::new(),
                    with: "$0$0".into(),
                    regex: Some(Regex::new(".+").unwrap()),
                })
                .collect(),
        };
        let re_fmt = MovieFormat::parse_with_rules("[Title]", &re_rules).unwrap();
        let re_out = re_fmt.render_with_meta("餅屋", "餅屋", &MediaMeta::default());
        assert!(re_out.len() <= MAX_REPLACE_OUTPUT_BYTES);
        assert!(re_out.starts_with("餅屋"));

        // Post-custom-tag & replace sanitization strips illegal Windows chars, trailing dots/spaces,
        // traversal "..", and prefixes Windows reserved device names.
        let unsafe_tag_rules = StyleRules {
            tags: vec![CustomTag {
                tag: "[cap]".into(),
                description: String::new(),
                source: TagSource::Regex,
                regex: Some(Regex::new("(.+)").unwrap()),
                group: 1,
                pad: None,
                prefix: String::new(),
                suffix: String::new(),
                case: None,
                fallback: String::new(),
            }],
            replace: Vec::new(),
        };
        let ep_fmt = Format::parse_with_rules("[cap]", &unsafe_tag_rules).unwrap();
        let sanitized = ep_fmt.render_with_meta(
            "Show",
            "",
            "bad:name/with\\illegal*chars?<>|.\u{202E} ",
            1,
            1,
            &MediaMeta::default(),
        );
        assert_eq!(sanitized, "badnamewithillegalchars");
        assert!(!has_invalid_filename_char(&sanitized));

        let reserved_out = ep_fmt.render_with_meta("Show", "", "CON", 1, 1, &MediaMeta::default());
        assert_eq!(reserved_out, "_CON");
        assert!(!is_windows_reserved_stem(&reserved_out));

        let traversal_out = ep_fmt.render_with_meta("Show", "", "..", 1, 1, &MediaMeta::default());
        assert_eq!(traversal_out, "");
    }
}
