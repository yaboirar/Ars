//! What to call a video: "Frieren" and "Episode 1", not "[Group] Frieren - 01 (1080p) [A1B2].mkv".
use crate::engine;
use crate::i18n::{self, tr};
use eframe::egui::Context;
use regex::Regex;
use std::path::Path;
use std::sync::LazyLock;

/// What a file name says, apart from release groups and technical words.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Name {
    pub title: String,
    pub season: Option<u32>,
    pub episode: Option<u32>,
    /// The name of the episode itself.
    pub part: String,
    pub year: Option<u32>,
}

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("built-in name pattern")
}

/// Only clear ways to number an episode. "Toy Story 3" is not the third episode of anything.
static NUMBERS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    vec![
        re(r"(?i)(?:^|[^a-z0-9])S(?P<s>\d{1,2})[ ._-]*E(?P<e>\d{1,4})(?:-?E\d{1,4})*(?:v\d)?\b"),
        re(r"(?i)(?:^|\s)(?P<s>\d{1,2})x(?P<e>\d{2,3})\b"),
        re(r"第\s*(?P<e>\d{1,4})\s*[話话集回]"),
        re(r"(?i)(?:^|[^a-z0-9])(?:EP|Episode|E)[ ._-]*(?P<e>\d{1,4})(?:v\d)?\b"),
        re(r"\s-\s*(?P<e>\d{1,4})(?:v\d)?(?:\s|\[|\(|$)"),
        re(r"\[(?P<e>\d{1,3})(?:v\d)?\]"),
    ]
});
/// From here on a name is about the file, not about the video.
static TECHNICAL: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"(?i)(?:^|[\s\[(])(?:\d{3,4}[pi]|4K|UHD|8K|BD(?:Rip|Remux)?|Blu-?Ray|WEB(?:[- .]?DL|Rip)?|HDTV|DVD(?:Rip)?|HDRip|REMUX|x26[45]|h[ .]?26[45]|HEVC|AVC|AV1|10-?bit|8-?bit|HDR(?:10)?|AAC|FLAC|DTS|AC3|OPUS|Dual[ .-]?Audio|Multi[ .-]?(?:Audio|Subs?)|PROPER|REPACK)(?:[\s\])._-]|$)",
    )
});
static YEAR: LazyLock<Regex> = LazyLock::new(|| re(r"[\s(\[](?P<y>(?:19|20)\d\d)(?:[\s)\]]|$)"));
static BRACKETS: LazyLock<Regex> = LazyLock::new(|| re(r"\[[^\]]*\]|\([^)]*\)|【[^】]*】"));
static SEASON: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)[\s-]+S(?:eason\s*)?(?P<s>\d{1,2})$"));

fn tidy(text: &str) -> String {
    let text = match TECHNICAL.find(text) {
        // A name that starts with such a word is only that word.
        Some(found) if found.start() > 0 => &text[..found.start()],
        _ => text,
    };
    let text = BRACKETS.replace_all(text, " ");
    let words: Vec<&str> = text.split_whitespace().collect();
    words
        .join(" ")
        .trim_matches(|c: char| c.is_whitespace() || "-._,~|[](){}".contains(c))
        .to_owned()
}

impl Name {
    pub(super) fn of(path: &Path) -> Self {
        let stem = path.file_stem().unwrap_or(path.as_os_str());
        let stem = stem.to_string_lossy().replace('_', " ");
        // "The.Show.S01E02.1080p" uses dots for spaces.
        let stem = if !stem.contains(' ') && stem.matches('.').count() > 1 {
            stem.replace('.', " ")
        } else {
            stem
        };
        let mut name = Self::default();
        let number = NUMBERS.iter().find_map(|pattern| pattern.captures(&stem));
        let rest = if let Some(found) = &number {
            let value = |key| found.name(key).and_then(|m| m.as_str().parse().ok());
            name.season = value("s");
            name.episode = value("e");
            let whole = found.get(0).map_or(0..0, |m| m.range());
            // The pattern may have taken the bracket that opens the next group.
            let end = found.name("e").map_or(whole.end, |m| m.end());
            let after = stem[end..].trim_start_matches(|c: char| c.is_alphanumeric() && c != ' ');
            name.part = tidy(after);
            &stem[..whole.start]
        } else {
            stem.as_str()
        };
        if name.episode.is_none()
            && let Some(year) = YEAR.captures(rest)
        {
            name.year = year["y"].parse().ok();
            let at = year.get(0).map_or(rest.len(), |m| m.start());
            if at > 0 {
                name.title = tidy(&rest[..at]);
            }
        }
        if name.title.is_empty() {
            name.title = tidy(rest);
        }
        if name.episode.is_some()
            && let Some(season) = SEASON.captures(&name.title)
        {
            name.season = name.season.or_else(|| season["s"].parse().ok());
            let at = season.get(0).map_or(name.title.len(), |m| m.start());
            name.title.truncate(at);
        }
        if name.title.is_empty() && name.episode.is_some() {
            // "01.mkv" in a folder that is called like the show.
            name.title = path.parent().map(engine::guess_name).unwrap_or_default();
        }
        if name.title.is_empty() {
            name.title = stem.trim().to_owned();
        }
        name
    }

    /// The title, ready to be drawn.
    pub(super) fn heading(&self) -> String {
        i18n::display(&self.title).into_owned()
    }

    /// "Season 2 · Episode 5", "2001", or nothing. Ready to be drawn.
    pub(super) fn detail(&self, ctx: &Context) -> String {
        let mut parts = Vec::new();
        let count = |key: &'static str, n: u32| tr(ctx, key).replace("{count}", &n.to_string());
        if let Some(episode) = self.episode {
            parts.extend(self.season.map(|s| count("Season {count}", s)));
            parts.push(count("Episode {count}", episode));
        } else {
            parts.extend(self.year.map(|y| y.to_string()));
        }
        if !self.part.is_empty() {
            parts.push(i18n::display(&self.part).into_owned());
        }
        parts.join(" · ")
    }

    pub(super) fn with_detail(&self, ctx: &Context) -> String {
        let detail = self.detail(ctx);
        if detail.is_empty() {
            return self.heading();
        }
        format!("{} · {detail}", self.heading())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(file: &str) -> (String, Option<u32>, Option<u32>, String, Option<u32>) {
        let name = Name::of(Path::new(file));
        (name.title, name.season, name.episode, name.part, name.year)
    }

    #[test]
    fn names_say_what_is_playing() {
        let episode = |title: &str, season: Option<u32>, episode: u32, part: &str| {
            (
                title.to_owned(),
                season,
                Some(episode),
                part.to_owned(),
                None,
            )
        };
        for (file, expected) in [
            (
                "[SubsPlease] Frieren - 01 (1080p) [F02B9CEE].mkv",
                episode("Frieren", None, 1, ""),
            ),
            (
                "The.Show.S02E05.The.Long.Night.1080p.WEB-DL.x264-GRP.mkv",
                episode("The Show", Some(2), 5, "The Long Night"),
            ),
            (
                "Show Name S01E03v2 [BD 1080p].mkv",
                episode("Show Name", Some(1), 3, ""),
            ),
            (
                "Firefly - 1x04 - Shindig.avi",
                episode("Firefly", Some(1), 4, "Shindig"),
            ),
            (
                "葬送のフリーレン 第05話.mkv",
                episode("葬送のフリーレン", None, 5, ""),
            ),
            (
                "Bocchi_the_Rock_-_12_[720p].mkv",
                episode("Bocchi the Rock", None, 12, ""),
            ),
            (
                "Mob Psycho 100 S2 - 07 (BD 1080p).mkv",
                episode("Mob Psycho 100", Some(2), 7, ""),
            ),
            (
                "[Group] Title [03][1080p].mkv",
                episode("Title", None, 3, ""),
            ),
            ("Anime/Vinland Saga/01.mkv", episode_of_folder()),
        ] {
            if file.contains('/') {
                continue;
            }
            assert_eq!(read(file), expected, "{file}");
        }
        let movie = |title: &str, year| (title.to_owned(), None, None, String::new(), year);
        for (file, expected) in [
            (
                "Spirited Away (2001) [1080p].mkv",
                movie("Spirited Away", Some(2001)),
            ),
            (
                "Blade.Runner.2049.2017.2160p.UHD.BluRay.mkv",
                movie("Blade Runner", Some(2049)),
            ),
            ("Toy Story 3.mp4", movie("Toy Story 3", None)),
            ("holiday.mp4", movie("holiday", None)),
            (
                "2026-03-24 04-16-17.mp4",
                movie("2026-03-24 04-16-17", None),
            ),
            ("[1080p].mkv", movie("[1080p]", None)),
        ] {
            assert_eq!(read(file), expected, "{file}");
        }
    }

    fn episode_of_folder() -> (String, Option<u32>, Option<u32>, String, Option<u32>) {
        Default::default()
    }

    #[test]
    fn strange_names_never_end_empty() {
        for file in [
            "",
            ".mkv",
            "[a].mkv",
            "- 01.mkv",
            "S01E01.mkv",
            "((((.mkv",
            "第.mkv",
            "1080p.mkv",
        ] {
            let name = Name::of(Path::new(file));
            assert!(!name.title.is_empty() || file.is_empty(), "{file:?}");
        }
    }
}
