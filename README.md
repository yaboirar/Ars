# <img src="assets/icon.png" width="32" align="absmiddle" alt="Ars" /> Ars

A fast desktop app for Windows and Linux to rename, convert, fix, recover, and organize your videos locally.

![Ars](assets/screenshots/home.png)

## Download

- **Windows:** [Ars-Setup-0.0.1.exe](https://github.com/yaboirar/Ars/releases/download/v0.0.1/Ars-Setup-0.0.1.exe) (recommended, adds a video right-click menu) or [Ars-v0.0.1-windows.zip](https://github.com/yaboirar/Ars/releases/download/v0.0.1/Ars-v0.0.1-windows.zip) (portable). If Windows SmartScreen warns about an unsigned app, click **More info**, then **Run anyway**.
- **Linux:** [Ars-0.0.1-linux-amd64.deb](https://github.com/yaboirar/Ars/releases/download/v0.0.1/Ars-0.0.1-linux-amd64.deb) (`sudo apt install ./Ars-0.0.1-linux-amd64.deb`) or [Ars-v0.0.1-linux-x86_64.tar.gz](https://github.com/yaboirar/Ars/releases/download/v0.0.1/Ars-v0.0.1-linux-x86_64.tar.gz) (portable).

## What it does

- **Rename Videos:** Clean up messy anime, TV, and movie filenames in bulk (for example `[SubsPlease] Frieren - 05 (1080p) [A1B2C3D4].mkv` to `Frieren S01E05.mkv`). Use built-in presets or your own pattern, add Find & Replace rules, check the preview first, and undo in one click.
- **Change Format:** Switch video formats like MKV, MP4, MOV, and WebM in seconds without re-encoding or losing video quality.
- **Diagnose & Fix:** Scan videos for playback or timeline problems and repair them.
- **Recover Video:** Salvage broken or cut-off MP4 and MKV recordings, with optional reference video support when a file is missing its header.
- **Audio & Subtitles:** Reorder or drop tracks, pick default languages, adjust subtitle timing, strip custom subtitle fonts, or embed and extract subtitle files.

## Details

- Everything runs on your PC with no account and no uploads. Renaming works completely offline; the video tools use FFmpeg if installed or download it once on first use.
- Originals stay untouched by default. If you turn on **Replace original**, old copies go to your Recycle Bin or Trash instead of being deleted permanently.
- Includes dark mode, warm light mode, compact mode, zoom up to 200%, 11 languages, and clean uninstall.
- Works with 26 video formats: MKV, MP4, MOV, AVI, WebM, M4V, WMV, FLV, MPG, MPEG, MPE, M2V, TS, MTS, M2TS, VOB, OGV, OGM, 3GP, 3G2, ASF, DIVX, F4V, MXF, RM, and RMVB.

## Screenshots

![Ars in warm light mode](assets/screenshots/light.png)

![Ars naming rules](assets/screenshots/naming-rules.png)

![Ars settings](assets/screenshots/settings.png)

## Documentation & license

[Usage guide](docs/usage.md) · [Changelog](docs/changelog.md) · [Build from source](docs/building.md) · [Benchmarks & security](docs/performance.md) · [Contributing](docs/contributing.md) · [Issues](https://github.com/yaboirar/Ars/issues)

Built by [@yaboirar](https://github.com/yaboirar). Code is under the [MIT License](LICENSE). Typography uses Allo v1.2.5 under the [SIL Open Font License 1.1](assets/fonts/allo/OFL.txt). See [third-party notices](docs/licenses/third-party-notices.md) for logo and dependency terms.
