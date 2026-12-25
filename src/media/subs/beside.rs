//! Finds the subtitle files that belong to a video.
use crate::engine;
use crate::media::compat::container_for_ext;
use crate::media::language_display;
use crate::media::tracks::normalize_lang;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

const FOLDERS: [&str; 5] = ["subs", "sub", "subtitles", "subtitle", "captions"];
const MAX_ENTRIES: usize = 20_000;
const MAX_FOUND: usize = 64;

/// Subtitle files next to `video` or in a `Subs` folder there, with the language when the name
/// tells it. Reads folders, so not for the interface thread.
pub fn beside(video: &Path) -> Vec<(PathBuf, Option<String>)> {
    let (Some(parent), Some(stem)) = (video.parent(), video.file_stem()) else {
        return Vec::new();
    };
    let stem = stem.to_string_lossy().to_lowercase();
    let (files, folders) = list(parent);
    let mut found: Vec<(PathBuf, Option<String>)> = Vec::new();
    let mut add = |files: Vec<PathBuf>, belongs_anyway: bool| {
        for file in files {
            if !is_subtitle(&file) {
                continue;
            }
            let name = file.file_stem().unwrap_or_default().to_string_lossy();
            let name = name.to_lowercase();
            let rest = name.strip_prefix(&stem);
            let is_ours =
                rest.is_some_and(|r| !r.starts_with(char::is_alphanumeric) && !is_other(r));
            if is_ours {
                found.push((file, language(rest.unwrap_or_default())));
            } else if belongs_anyway {
                found.push((file, language(&name)));
            }
        }
    };
    let is_video = |file: &&PathBuf| {
        let extension = file.extension().and_then(|e| e.to_str());
        extension.and_then(container_for_ext).is_some()
    };
    let is_only_video = files.iter().filter(is_video).take(2).count() < 2;
    add(files, false);
    let is_named = |folder: &Path, names: &[&str]| {
        let name = folder.file_name().unwrap_or_default().to_string_lossy();
        names.contains(&name.to_lowercase().as_str())
    };
    for folder in folders.iter().filter(|f| is_named(f, &FOLDERS)).take(5) {
        let (files, folders) = list(folder);
        add(files, is_only_video);
        for folder in folders.iter().filter(|f| is_named(f, &[&stem])).take(1) {
            add(list(folder).0, true);
        }
    }
    found.truncate(MAX_FOUND);
    found.sort_by(|a, b| (a.0.components().count(), &a.0).cmp(&(b.0.components().count(), &b.0)));
    found
}

/// The files and the folders in `folder`, without links.
fn list(folder: &Path) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let (mut files, mut folders) = (Vec::new(), Vec::new());
    let Ok(entries) = fs::read_dir(engine::extended_path(folder)) else {
        return (files, folders);
    };
    for entry in entries.take(MAX_ENTRIES).filter_map(Result::ok) {
        let path = folder.join(entry.file_name());
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if engine::is_reparse_or_symlink(&path, &meta) {
            continue;
        }
        if meta.is_dir() {
            folders.push(path);
        } else if meta.is_file() {
            files.push(path);
        }
    }
    (files, folders)
}

fn is_subtitle(file: &Path) -> bool {
    let Some(extension) = file.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    match extension.to_ascii_lowercase().as_str() {
        "srt" | "ass" | "ssa" | "vtt" | "smi" | "sami" | "mpl" | "jss" | "pjs" | "stl" | "scc"
        | "lrc" | "mks" => true,
        // Also the pictures of a DVD, together with an `.idx`.
        "sub" => {
            let mut start = [0; 4];
            let read = fs::File::open(engine::extended_path(file))
                .and_then(|mut file| file.read_exact(&mut start));
            read.is_ok() && start != [0, 0, 1, 0xba]
        }
        _ => false,
    }
}

/// `Movie 2.srt` belongs to another film than `Movie.mkv`.
fn is_other(rest: &str) -> bool {
    rest.starts_with(' ')
        && rest
            .trim_start_matches([' ', '-', '_'])
            .starts_with(|c: char| c.is_ascii_digit())
}

pub fn language(name: &str) -> Option<String> {
    // The last one wins, because names of films have words of languages as well.
    name.split(|c: char| !c.is_alphanumeric())
        .rev()
        .find_map(language_of)
}

fn language_of(word: &str) -> Option<String> {
    const NAMES: [(&str, &str); 26] = [
        ("dutch", "dut"),
        ("italian", "ita"),
        ("polish", "pol"),
        ("czech", "cze"),
        ("danish", "dan"),
        ("finnish", "fin"),
        ("greek", "gre"),
        ("hebrew", "heb"),
        ("hungarian", "hun"),
        ("malay", "may"),
        ("norwegian", "nor"),
        ("romanian", "rum"),
        ("swedish", "swe"),
        ("thai", "tha"),
        ("ukrainian", "ukr"),
        ("vietnamese", "vie"),
        ("croatian", "hrv"),
        ("bulgarian", "bul"),
        ("slovak", "slo"),
        ("slovenian", "slv"),
        ("serbian", "srp"),
        ("estonian", "est"),
        ("latvian", "lav"),
        ("lithuanian", "lit"),
        ("persian", "per"),
        ("catalan", "cat"),
    ];
    if let Some(code) = normalize_lang(word) {
        return Some(code.to_owned());
    }
    if let Some((_, code)) = NAMES.iter().find(|(name, _)| *name == word) {
        return Some((*code).to_owned());
    }
    // Words that are much more often something else.
    let is_word = matches!(
        word,
        "no" | "it" | "he" | "el" | "is" | "sub" | "may" | "per" | "fin"
    );
    let is_code = (2..=3).contains(&word.len()) && word.chars().all(|c| c.is_ascii_lowercase());
    (is_code && !is_word && language_display(word) != word.to_uppercase()).then(|| word.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(files: &[&str], video: &str) -> Vec<String> {
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let next = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!("ars-beside-{}-{next}", std::process::id()));
        for file in files.iter().chain([&video]) {
            let path = root.join(file);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, "12345").unwrap();
        }
        let list = beside(&root.join(video))
            .into_iter()
            .map(|(path, language)| {
                let name = path.strip_prefix(&root).unwrap().to_string_lossy();
                let language = language.map(|l| format!("={l}")).unwrap_or_default();
                name.replace('\\', "/") + &language
            })
            .collect();
        fs::remove_dir_all(&root).unwrap();
        list
    }

    #[test]
    fn next_to_the_video() {
        let files = [
            "Movie.srt",
            "Movie.en.srt",
            "Movie.pt-br.forced.ass",
            "movie_German.VTT",
            "Movie.nl.sub",
            "Movie 2.srt",
            "Movies.srt",
            "Other.srt",
            "Movie.txt",
        ];
        assert_eq!(
            found(&files, "Movie.mkv"),
            [
                "Movie.en.srt=eng",
                "Movie.nl.sub=nl",
                "Movie.pt-br.forced.ass=por",
                "Movie.srt",
                "movie_German.VTT=ger",
            ]
        );
    }

    #[test]
    fn in_a_subs_folder() {
        let files = ["Subs/2_English.srt", "Subs/3_French.srt", "Subs/x.idx"];
        assert_eq!(
            found(&files, "Movie.mkv"),
            ["Subs/2_English.srt=eng", "Subs/3_French.srt=fre"]
        );
        let files = [
            "Show S01E02.mkv",
            "Subs/Show S01E01.eng.srt",
            "Subs/Show S01E02.eng.srt",
            "Subs/2_English.srt",
            "Subs/Show S01E01/3_Swedish.srt",
            "Subs/Show S01E02/3_Swedish.srt",
        ];
        assert_eq!(
            found(&files, "Show S01E01.mkv"),
            [
                "Subs/Show S01E01.eng.srt=eng",
                "Subs/Show S01E01/3_Swedish.srt=swe",
            ]
        );
    }

    #[test]
    fn nothing_there() {
        assert!(beside(Path::new("Z:/not/here.mkv")).is_empty());
        assert!(beside(Path::new("")).is_empty());
    }
}
