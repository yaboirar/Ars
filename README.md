# <img src="assets/icon.png" width="32" align="absmiddle" alt="Ars" /> Ars

A fast desktop app for Windows and Linux that plays, renames, converts, shrinks, cuts, crops, fixes, and recovers your videos, right on your own computer, with native pure-Rust plugins for After Effects, Premiere Pro, Media Encoder, and EffectCraft on Windows.

![Ars](assets/screenshots/home.png)

## Download

- **Windows:** [Ars-Setup-0.0.3.exe](https://github.com/yaboirar/Ars/releases/download/v0.0.3/Ars-Setup-0.0.3.exe) (recommended, adds a video right-click menu and bundles the editor plugins) or [Ars-v0.0.3-windows.zip](https://github.com/yaboirar/Ars/releases/download/v0.0.3/Ars-v0.0.3-windows.zip) (no install needed). Windows may say it "protected your PC" the first time you open Ars, because the app is new. Click **More info**, then **Run anyway**.
- **Linux (Ubuntu 24.04 or newer):** [Ars-0.0.3-linux-amd64.deb](https://github.com/yaboirar/Ars/releases/download/v0.0.3/Ars-0.0.3-linux-amd64.deb) (`sudo apt install ./Ars-0.0.3-linux-amd64.deb`) or [Ars-v0.0.3-linux-x86_64.tar.gz](https://github.com/yaboirar/Ars/releases/download/v0.0.3/Ars-v0.0.3-linux-x86_64.tar.gz) (no install needed).

## Requirements

| | Windows | Linux |
| --- | --- | --- |
| **System** | Windows 10 or 11, 64-bit | Ubuntu 24.04 or newer, or another Linux with glibc 2.39 or newer, 64-bit |
| **Processor** | 64-bit Intel or AMD | 64-bit Intel or AMD, with 2 cores or more |
| **RAM** | 4 GB, or 8 GB to compress 4K videos | 4 GB, or 8 GB to compress 4K videos |
| **Storage** | 220 MB | 200 MB |

- You also need free space for the videos you make. Each one is a new file, often as large as the original.
- A graphics card is not required. One that can decode your video makes playing it lighter.
- Ars itself is light. On Windows, Task Manager shows about 10 MB of RAM when it is open and about 55 MB while it plays a 1080p video. On Linux, it is about 20 MB when open and 100 to 130 MB while playing, measured without a graphics card. Compressing needs the most, up to 3 GB for a 4K video.

## What it does

- **Ars Player:** Watch nearly any video or music file in its own window, with subtitles, audio tracks, chapters, and speeds from 0.25x to 4x. The rest of the folder is next in line, and it goes on where you stopped.
- **Rename Videos:** Clean up messy anime, TV, and movie filenames, a whole folder at a time. `[SubsPlease] Frieren - 05 (1080p) [A1B2C3D4].mkv` becomes `Frieren S01E05.mkv`. Pick a ready-made style or make your own, see every new name before anything changes, and undo in one click.
- **Change Format:** Turn an MKV into an MP4, MOV, and more in seconds, with no loss of quality.
- **Compress:** Make a video smaller with H.264, H.265, or AV1 and optional GPU acceleration (NVENC, QSV, AMF). Pick High, Medium, or Small, or type the size it should have, like 25 MB, with sample-calibrated size estimates.
- **Trim & Join:** Keep a part of a video, cut a part out, or put several videos together. **Fast** keeps the original quality, **Exact** cuts exactly where you want.
- **Crop:** Auto-detect and remove letterbox and pillarbox black bars over a live shaded preview, fine-tune each edge in pixels, and export with **Crop**, **Fill**, or **Fit** framing.
- **Diagnose & Fix:** Check why a video won't play properly and repair it when possible.
- **Recover Video:** Rescue MP4 and MKV recordings that were cut off or won't open. If one needs a good video from the same camera, Ars looks for it in the same folder.
- **Audio & Subtitles:** Remove or reorder audio and subtitles, choose which language plays first, fix subtitle timing, and add or save subtitle files.
- **Video Editor Plugins (Windows):** Pure-Rust native plugins bundled offline with Ars and managed in **Settings -> Video editors**: **After Effects** (`Ars.aex`), **Premiere Pro & Media Encoder** (`ArsPremiere.prm` + `ArsPremiereEffects.aex`), and **EffectCraft** (`--effectcraft-helper`).
- **Command line (Linux):** Run every Ars tool headlessly from the terminal (`ars rename`, `ars remux`, `ars compress`, `ars trim`, `ars join`, `ars diagnose`, `ars fix`, `ars recover`, `ars tracks`, `ars info`, `ars play`, and more) with `--dry-run`, `--json`, and `--help`.

## Details

- No account, no uploads, and nothing else to install. Everything works offline.
- Your original videos are kept. If you turn on **Replace original**, the old copy goes to the Recycle Bin or Trash, so you can still get it back.
- Dark and light mode, a compact view, zoom up to 200%, and 11 languages.
- Works with 26 video formats: MKV, MP4, MOV, AVI, WebM, M4V, WMV, FLV, MPG, MPEG, MPE, M2V, TS, MTS, M2TS, VOB, OGV, OGM, 3GP, 3G2, ASF, DIVX, F4V, MXF, RM, and RMVB.

## Screenshots

![Ars Player](assets/screenshots/player.png)

![Ars Compress](assets/screenshots/compress.png)

![Ars Crop](assets/screenshots/crop.png)

![Ars Player on Linux](assets/screenshots/linux-player.png)

![Ars on Linux](assets/screenshots/linux.png)

![Ars in warm light mode](assets/screenshots/light.png)

![Ars naming rules](assets/screenshots/naming-rules.png)

![Ars settings](assets/screenshots/settings.png)

## Documentation & license

[Usage guide](docs/usage.md) · [Changelog](docs/changelog.md) · [Build from source](docs/building.md) · [Benchmarks & security](docs/performance.md) · [Contributing](docs/contributing.md) · [Issues](https://github.com/yaboirar/Ars/issues)

Built by [@yaboirar](https://github.com/yaboirar). Code is under the [MIT License](LICENSE). The Windows downloads include [FFmpeg](https://ffmpeg.org) with x264 and x265, so as a whole they are under the [GPLv3](docs/licenses/third-party-notices.md#ffmpeg). Typography uses Allo v1.2.5 under the [SIL Open Font License 1.1](assets/fonts/allo/OFL.txt). See [third-party notices](docs/licenses/third-party-notices.md) for logo and dependency terms.
