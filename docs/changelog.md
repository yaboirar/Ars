<div align="center">

# What's new in Ars

Plain-English notes for every release.

[Home](../README.md) · [Latest download](https://github.com/yaboirar/Ars/releases/latest) · [How to use](usage.md)

</div>

---

## 0.0.1 - 2026-12-21

Initial release of **Ars**, a local desktop video file manager for Windows and Linux.

- **Five tools in one window.** **Rename Videos** (with `Files` and `Naming rules` tabs), **Change Format** (remux without re-encoding), **Diagnose & Fix** (Quick and cancelable Deep scan), **Recover Video** (with optional reference file), and **Audio & Subtitles** (reorder, set defaults, drop tracks, shift subtitle timing, strip styling/metadata, add/extract subtitles).
- **Welcome screen & sidebar navigation.** Fresh launches open on a Welcome screen; pick any tool in the left sidebar, switch between dark mode and warm parchment light mode, adjust zoom up to 200%, toggle compact mode, and choose from 11 languages.
- **Custom naming & Find & Replace.** Separate episode and movie formats with presets (`Standard`, `With title`, `Plex / Jellyfin`, `Anime`), editable episode titles, manual episode/movie marking, video-type filters across 26 containers, and ordered Find & Replace rules.
- **Safe file handling.** Renames check for duplicates and support one-click **Undo last batch** (including case-only and swapped names). Media tools leave originals untouched by default; optional **Replace original** writes to a temporary file first, verifies streams and duration, and moves the original to the Recycle Bin / Trash instead of deleting it permanently.
- **On-demand verified FFmpeg.** Uses an installed `ffmpeg`/`ffprobe` if available, or downloads a build on first use with TLS 1.2+, size limits, SHA-256 checksum verification, archive path validation, and protocol/format isolation at runtime.
- **Hardened internals & responsive UI.** CPU pixel-buffer rendering with virtualized rows, bounded subprocess/parser/IPC limits, symlink/junction checks, `0o700`/`0o600` Linux runtime/trash permissions, non-truncating narrow-window file counts, and patched lockfile dependencies (`rustix 1.1.6`, `serde_json 1.0.157`, `url 2.5.9`, `form_urlencoded 1.2.3`).
