//! CLI subcommands for batch video renaming (`ars rename`) and undoing (`ars undo`).

use super::{CliError, abs_path, has_help_flag, print_json, split_flag, take_path, take_value};
use crate::containers::VIDEO_CONTAINERS;
use crate::engine::{self, Change, MediaKind, MediaMarkers, Row, Settings};
use crate::naming::{self, EPISODE_PRESETS, EPISODE_TAGS, MOVIE_PRESETS, MOVIE_TAGS, ReplaceRule};
use serde::Serialize;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

#[derive(Serialize)]
struct RenameRowJson {
    source: String,
    target: Option<String>,
    kind: &'static str,
    status: String,
    ready: bool,
}

#[derive(Serialize)]
struct RenameOutputJson {
    dry_run: bool,
    applied: usize,
    ready: usize,
    skipped: usize,
    rows: Vec<RenameRowJson>,
}

#[derive(Serialize)]
struct UndoChangeJson {
    from: String,
    to: String,
}

#[derive(Serialize)]
struct UndoOutputJson {
    restored: usize,
    changes: Vec<UndoChangeJson>,
}

fn resolve_episode_format(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "standard" => EPISODE_PRESETS[0].1.to_owned(),
        "with-title" | "with_title" | "title" => EPISODE_PRESETS[1].1.to_owned(),
        "plex" | "jellyfin" | "plex-jellyfin" => EPISODE_PRESETS[2].1.to_owned(),
        "anime" => EPISODE_PRESETS[3].1.to_owned(),
        _ => raw.to_owned(),
    }
}

fn resolve_movie_format(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "standard" => MOVIE_PRESETS[0].1.to_owned(),
        "detailed" => MOVIE_PRESETS[1].1.to_owned(),
        "edition" => MOVIE_PRESETS[2].1.to_owned(),
        "simple" => MOVIE_PRESETS[3].1.to_owned(),
        _ => raw.to_owned(),
    }
}

pub(super) fn run_rename(args: &[OsString]) -> Result<i32, CliError> {
    if args.is_empty() || has_help_flag(args) {
        print_rename_help();
        return Ok(0);
    }

    let mut data_dir_override: Option<PathBuf> = None;
    let mut show_name: Option<String> = None;
    let mut format: Option<String> = None;
    let mut movie_format: Option<String> = None;
    let mut force_kind: Option<MediaKind> = None;
    let mut extra_rules: Vec<ReplaceRule> = Vec::new();
    let mut clear_saved_rules = false;
    let mut default_season: Option<u32> = None;
    let mut first_episode: Option<u32> = None;
    let mut manual_numbering: Option<bool> = None;
    let mut auto_detect: Option<bool> = None;
    let mut subfolders: Option<bool> = None;
    let mut filter_exts: Vec<String> = Vec::new();
    let mut dry_run = false;
    let mut json = false;
    let mut quiet = false;
    let mut list_presets = false;
    let mut list_tags = false;
    let mut inputs: Vec<PathBuf> = Vec::new();

    let mut iter = args.iter();
    let mut literal = false;
    while let Some(arg) = iter.next() {
        if !literal && arg == "--" {
            literal = true;
            continue;
        }
        if !literal
            && let Some(s) = arg.to_str()
            && s.starts_with('-')
            && s != "-"
        {
            let (flag, inline) = split_flag(s);
            match flag {
                "-s" | "--show" => show_name = Some(take_value(flag, inline, &mut iter)?),
                "-f" | "--format" => format = Some(take_value(flag, inline, &mut iter)?),
                "--movie-format" => movie_format = Some(take_value(flag, inline, &mut iter)?),
                "--movie" => force_kind = Some(MediaKind::Movie),
                "--episode" => force_kind = Some(MediaKind::Episode),
                "--replace" => {
                    let spec = take_value(flag, inline, &mut iter)?;
                    let Some((find, replace)) = spec.split_once('=') else {
                        return Err(CliError::Usage(
                            "--replace expects FIND=REPLACE (e.g. --replace ' =.')".into(),
                        ));
                    };
                    if find.is_empty() {
                        return Err(CliError::Usage(
                            "--replace FIND part cannot be empty".into(),
                        ));
                    }
                    extra_rules.push(ReplaceRule {
                        find: find.to_owned(),
                        replace: replace.to_owned(),
                    });
                }
                "--no-saved-rules" => clear_saved_rules = true,
                "--season" => {
                    let v = take_value(flag, inline, &mut iter)?;
                    let n: u32 = v
                        .parse()
                        .map_err(|_| CliError::Usage(format!("invalid --season '{v}'")))?;
                    default_season = Some(n.min(999));
                }
                "--first-episode" => {
                    let v = take_value(flag, inline, &mut iter)?;
                    let n: u32 = v
                        .parse()
                        .map_err(|_| CliError::Usage(format!("invalid --first-episode '{v}'")))?;
                    first_episode = Some(n.min(9999));
                }
                "--manual" => manual_numbering = Some(true),
                "--no-manual" => manual_numbering = Some(false),
                "--no-auto-detect" => auto_detect = Some(false),
                "--auto-detect" => auto_detect = Some(true),
                "--no-subfolders" => subfolders = Some(false),
                "--subfolders" => subfolders = Some(true),
                "--ext" => {
                    let v = take_value(flag, inline, &mut iter)?;
                    for part in v.split(',') {
                        let clean = part.trim().trim_start_matches('.').to_ascii_lowercase();
                        if clean.is_empty() {
                            continue;
                        }
                        if !VIDEO_CONTAINERS.iter().any(|(ext, _)| *ext == clean) {
                            return Err(CliError::Usage(format!(
                                "unsupported video extension '{clean}'"
                            )));
                        }
                        filter_exts.push(clean);
                    }
                }
                "-n" | "--dry-run" => dry_run = true,
                "--json" => json = true,
                "-q" | "--quiet" => quiet = true,
                "--list-presets" => list_presets = true,
                "--list-tags" => list_tags = true,
                "--data-dir" => data_dir_override = Some(take_path(flag, inline, &mut iter)?),
                _ => {
                    return Err(CliError::Usage(format!(
                        "unknown option '{flag}' for 'rename' (run 'ars help rename')"
                    )));
                }
            }
            continue;
        }
        inputs.push(abs_path(Path::new(arg)));
    }

    if list_presets {
        print_presets();
        return Ok(0);
    }
    if list_tags {
        print_tags();
        return Ok(0);
    }
    if inputs.is_empty() {
        return Err(CliError::Usage(
            "pass a folder or one or more video files to rename".into(),
        ));
    }

    let data_dir = data_dir_override
        .map(|p| abs_path(&p))
        .unwrap_or_else(engine::data_dir);
    let mut settings = Settings::load(&data_dir.join("settings.json"));
    if let Some(f) = format {
        settings.number_format = resolve_episode_format(&f);
    }
    if let Some(mf) = movie_format {
        settings.movie_format = resolve_movie_format(&mf);
    }
    if clear_saved_rules {
        settings.replace_rules.clear();
    }
    if !extra_rules.is_empty() {
        settings.replace_rules.extend(extra_rules);
        settings.replace_rules.truncate(32);
    }
    if let Some(s) = default_season {
        settings.default_season = s;
    }
    if let Some(e) = first_episode {
        settings.first_episode = e;
    }
    if let Some(m) = manual_numbering {
        settings.manual_numbering = m;
    }
    if let Some(a) = auto_detect {
        settings.auto_detect = a;
    }
    if let Some(sub) = subfolders {
        settings.subfolders = sub;
    }
    if !filter_exts.is_empty() {
        filter_exts.sort_unstable();
        filter_exts.dedup();
        for ext in &filter_exts {
            if !settings.home_filter_options.contains(ext) {
                settings.home_filter_options.push(ext.clone());
            }
        }
        settings.filter_extensions = filter_exts;
    }

    let (root, files) = collect_rename_targets(&inputs, &settings)?;
    if files.is_empty() {
        if json {
            print_json(&RenameOutputJson {
                dry_run,
                applied: 0,
                ready: 0,
                skipped: 0,
                rows: Vec::new(),
            })?;
        } else if !quiet {
            println!("No matching video files found.");
        }
        return Ok(0);
    }

    let markers_path = data_dir.join("media-markers.json");
    let mut persisted_markers = engine::load_media_markers(&markers_path);
    let mut plan_markers: MediaMarkers = persisted_markers.clone();
    if let Some(kind) = force_kind {
        for f in &files {
            plan_markers.insert(engine::media_marker_key(f), kind.into());
        }
    }

    let resolved_show = match show_name {
        Some(name) => name,
        None if settings.auto_name => engine::guess_name(&root),
        None => String::new(),
    };

    let rows = engine::plan_with_markers(&root, &resolved_show, &files, &settings, &plan_markers)
        .map_err(CliError::Failed)?;

    let changes: Vec<Change> = rows
        .iter()
        .filter(|r| r.ready && r.included)
        .filter_map(|r| {
            r.target.as_ref().map(|t| Change {
                source: r.source.clone(),
                target: t.clone(),
            })
        })
        .collect();

    let ready_count = changes.len();
    let skipped_count = rows.len().saturating_sub(ready_count);
    let mut applied_count = 0usize;

    if !dry_run && !changes.is_empty() {
        let history = data_dir.join("native-last-batch.json");
        applied_count = engine::rename_batch(&changes, &history).map_err(CliError::Failed)?;
        engine::move_media_markers(&mut persisted_markers, &changes);
        let _ = engine::save_media_markers(&markers_path, &persisted_markers);
    }

    if json {
        let out = RenameOutputJson {
            dry_run,
            applied: applied_count,
            ready: ready_count,
            skipped: skipped_count,
            rows: rows.iter().map(row_to_json).collect(),
        };
        print_json(&out)?;
    } else if !quiet {
        for r in &rows {
            if r.ready {
                let verb = if dry_run { "WOULD RENAME" } else { "RENAMED" };
                println!("[{verb}] {} -> {}", r.original, r.output);
            } else {
                println!("[{}] {}", r.status.to_uppercase(), r.original);
            }
        }
        if dry_run {
            println!(
                "Dry run: {} ready, {} unchanged/skipped (run without --dry-run to apply).",
                ready_count, skipped_count
            );
        } else if applied_count > 0 {
            println!(
                "Renamed {} file(s) ({} unchanged/skipped). Run 'ars undo' to revert.",
                applied_count, skipped_count
            );
        } else {
            println!("Nothing to rename ({} unchanged/skipped).", skipped_count);
        }
    }

    Ok(0)
}

fn row_to_json(row: &Row) -> RenameRowJson {
    RenameRowJson {
        source: row.source.display().to_string(),
        target: row.target.as_ref().map(|p| p.display().to_string()),
        kind: match row.kind {
            MediaKind::Episode => "episode",
            MediaKind::Movie => "movie",
        },
        status: row.status.to_string(),
        ready: row.ready,
    }
}

fn collect_rename_targets(
    inputs: &[PathBuf],
    settings: &Settings,
) -> Result<(PathBuf, Vec<PathBuf>), CliError> {
    if inputs.len() == 1 && inputs[0].is_dir() {
        let root = engine::real_folder(&inputs[0]);
        let files = engine::scan(&root, settings).map_err(CliError::Failed)?;
        return Ok((root, files));
    }

    let mut files = Vec::new();
    let mut root: Option<PathBuf> = None;
    for path in inputs {
        if path.is_dir() {
            let dir = engine::real_folder(path);
            if root.is_none() {
                root = Some(dir.clone());
            }
            files.extend(engine::scan(&dir, settings).map_err(CliError::Failed)?);
        } else if path.is_file() {
            if root.is_none()
                && let Some(parent) = path.parent()
            {
                root = Some(engine::real_folder(parent));
            }
            files.push(path.clone());
        } else {
            return Err(CliError::Failed(format!(
                "path not found: {}",
                path.display()
            )));
        }
    }
    let files = engine::in_real_folders(files);
    let root = root.unwrap_or_else(|| PathBuf::from("."));
    Ok((root, files))
}

pub(super) fn run_undo(args: &[OsString]) -> Result<i32, CliError> {
    if has_help_flag(args) {
        print_undo_help();
        return Ok(0);
    }
    let mut data_dir_override: Option<PathBuf> = None;
    let mut json = false;
    let mut quiet = false;

    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        let Some(s) = arg.to_str() else {
            return Err(CliError::Usage("unexpected argument for 'undo'".into()));
        };
        let (flag, inline) = split_flag(s);
        match flag {
            "--json" => json = true,
            "-q" | "--quiet" => quiet = true,
            "--data-dir" => data_dir_override = Some(take_path(flag, inline, &mut iter)?),
            _ => {
                return Err(CliError::Usage(format!(
                    "unknown option '{flag}' for 'undo' (run 'ars help undo')"
                )));
            }
        }
    }

    let data_dir = data_dir_override
        .map(|p| abs_path(&p))
        .unwrap_or_else(engine::data_dir);
    let history = data_dir.join("native-last-batch.json");
    let staged = history.with_extension("staged");
    if !history.is_file() && !staged.is_file() {
        return Err(CliError::Failed("No rename batch to undo.".into()));
    }

    let changes = engine::undo_with_changes(&history).map_err(CliError::Failed)?;
    let markers_path = data_dir.join("media-markers.json");
    let mut markers = engine::load_media_markers(&markers_path);
    engine::move_media_markers(&mut markers, &changes);
    let _ = engine::save_media_markers(&markers_path, &markers);

    if json {
        let out = UndoOutputJson {
            restored: changes.len(),
            changes: changes
                .iter()
                .map(|c| UndoChangeJson {
                    from: c.source.display().to_string(),
                    to: c.target.display().to_string(),
                })
                .collect(),
        };
        print_json(&out)?;
    } else if !quiet {
        for c in &changes {
            let from = c
                .source
                .file_name()
                .map(|n| n.to_string_lossy())
                .unwrap_or_default();
            let to = c
                .target
                .file_name()
                .map(|n| n.to_string_lossy())
                .unwrap_or_default();
            println!("[RESTORED] {from} -> {to}");
        }
        println!("Restored {} file(s).", changes.len());
    }

    Ok(0)
}

fn print_presets() {
    println!("Episode presets (--format <preset-or-pattern>):");
    for (name, pattern) in EPISODE_PRESETS {
        let example = naming::style_example(pattern, false, "Frieren", "Beyond Journey's End");
        println!("  {name:<16} {pattern:<46} e.g. {example}");
    }
    println!("\nMovie presets (--movie-format <preset-or-pattern>):");
    for (name, pattern) in MOVIE_PRESETS {
        let example = naming::style_example(pattern, true, "Spirited Away", "");
        println!("  {name:<16} {pattern:<46} e.g. {example}");
    }
}

fn print_tags() {
    println!("Episode tags:");
    for (tag, desc) in EPISODE_TAGS {
        println!("  {tag:<12} {desc}");
    }
    println!("\nMovie tags:");
    for (tag, desc) in MOVIE_TAGS {
        println!("  {tag:<12} {desc}");
    }
}

pub(super) fn print_rename_help() {
    println!(
        "USAGE:\n  \
           ars rename [options] <folder-or-files...>\n\n\
         OPTIONS:\n  \
           -s, --show <name>          Show/series name (auto-guessed from folder if omitted)\n  \
           -f, --format <pattern>     Episode format or preset (standard, with-title, plex, anime)\n  \
           --movie-format <pattern>   Movie format or preset (standard, detailed, edition, simple)\n  \
           --movie / --episode        Force all target files to be treated as movies or episodes\n  \
           --replace <find>=<repl>    Add a Find & Replace rule (repeatable)\n  \
           --no-saved-rules           Ignore Find & Replace rules saved in settings\n  \
           --season <n>               Default season when none is detected\n  \
           --first-episode <n>        First episode number for manual/sequential numbering\n  \
           --manual / --no-manual     Number unmatched files sequentially\n  \
           --no-auto-detect           Disable automatic episode detection\n  \
           --no-subfolders            Scan only the top-level folder\n  \
           --ext <ext[,ext...]>       Only include these video extensions (e.g. mkv,mp4)\n  \
           -n, --dry-run              Preview planned renames without modifying files\n  \
           --json                     Output structured JSON\n  \
           -q, --quiet                Suppress normal output\n  \
           --list-presets             Show built-in episode and movie naming presets\n  \
           --list-tags                Show supported format tags\n  \
           --data-dir <dir>           Use a custom Ars settings/history folder"
    );
}

pub(super) fn print_undo_help() {
    println!(
        "USAGE:\n  \
           ars undo [options]\n\n\
         Undoes the most recent rename batch (shared with Ars desktop Undo).\n\n\
         OPTIONS:\n  \
           --json               Output structured JSON\n  \
           -q, --quiet          Suppress normal output\n  \
           --data-dir <dir>     Use a custom Ars settings/history folder"
    );
}
