<div align="center">

# What's new in Ars

Plain-English notes for every release.

[Home](../README.md) · [Latest download](https://github.com/yaboirar/Ars/releases/latest) · [How to use](usage.md)

</div>

---

## 0.0.3 - 2026-12-31

Ars gains black bar cropping, faster GPU-accelerated compression with codec choices, update alerts, and native pure-Rust plugins for After Effects, Premiere Pro, Media Encoder, and EffectCraft on Windows.

New tools and features:

- **Crop.** Automatically detect and remove letterbox and pillarbox black bars, fine-tune Top, Bottom, Left, and Right pixel edges over a live shaded preview, and export with **Crop**, **Fill** (stretch without cutting off content), or **Fit** framing.
- **Faster Compress with GPU and codecs.** Choose **H.264**, **H.265**, or **AV1**, toggle optional hardware acceleration on NVIDIA NVENC, Intel QSV, and AMD AMF (with automatic CPU fallback), and see sample-calibrated size estimates before encoding.
- **Update notifications.** Ars can check GitHub Releases automatically over HTTPS and notify you when a new version is available, controlled from **Settings -> Updates**.
- **Native video editor plugins (Windows, pure Rust).** All plugins are bundled in the single Ars package and synced offline from **Settings -> Video editors** (zero C++, zero Creative Cloud or online editor calls):
  - **Adobe After Effects (`Ars.aex`):** Native MKV, WebM, FLV, TS, and related container import; dockable `Ars` panel with multi-track audio switching, embedded and text-layer subtitles synced to clip cuts, and crop; GPU-accelerated `Ars Render` output module (MP4, WebM, MKV, MOV ProRes, GIF); and native `Ars Subtitles` effect with Multi-Frame Rendering support.
  - **Adobe Premiere Pro & Media Encoder (`ArsPremiere.prm` + `ArsPremiereEffects.aex`):** Native multi-track container importer, GPU-accelerated `Ars Render` exporter, and pure `eFKT` video effects (`Ars Subtitles` and `Ars Black Bar Crop`).
  - **EffectCraft (`--effectcraft-helper`):** Built-in External Effect Helper Protocol v1 providing `Ars Black Bar Crop` and `Ars Subtitles`.

Fixed and hardened:

- Refused symlinks and junctions on editor plugin sync/install paths and serialized concurrent startup syncs with a named mutex.
- Kept background progress bars responsive while throttling high-frequency repaint wakeups so CPU stays low.
- Added a safety cap on parsed subtitle cues (`100,000`) to protect memory against malformed SRT, VTT, and ASS files.
- Fixed multi-track Premiere importer stream isolation so closing or quieting one stream does not tear down active sibling streams, and moved `ffprobe` outside the shared registry lock.
- Fixed small-frame subtitle clamping in EffectCraft and scoped handle locking in Premiere effects.
- Added an internal safety guard against accidental double-free on reused importer instance pointers, and verified `ars-maintenance` builds cleanly alongside `ars`.

The Windows downloads include FFmpeg with x264 and x265, so as a whole they are under the GPLv3. The source code of Ars stays under the MIT license.

## 0.0.2 - 2026-12-26

Ars can now play your videos, make them smaller, and cut them. Three new tools join the five from 0.0.1:

- **Ars Player.** Watch nearly any video or music file in its own window, with subtitles, audio tracks, chapters, and speeds from 0.25x to 4x. Open one episode, and the rest of the folder is next in line. It goes on where you stopped.
- **Compress.** Make a video smaller. Pick High, Medium, or Small, or type the size it should have, like 25 MB. You see the estimated size before you start.
- **Trim & Join.** Keep a part of a video, cut a part out, or put several videos together. **Fast** keeps the original quality. **Exact** cuts exactly where you want.
- **Command line (CLI).** Run every Ars tool straight from the terminal on Linux (`ars rename`, `ars undo`, `ars remux`, `ars compress`, `ars trim`, `ars join`, `ars diagnose`, `ars fix`, `ars recover`, `ars tracks`, `ars info`, `ars play`, and `ars ffmpeg`), with `--dry-run`, `--json`, and `--help`. Works headless over SSH without opening a window, and shares undo history with the desktop app.

Good to know:

- **Your originals are kept.** The new tools save a new file, just like the others.
- **Light.** In our test on Windows, the player needed about 55 MB of memory for a 1080p video. On Linux without a graphics card, it was 100 to 130 MB.
- **On Windows,** right-click a video and choose **Open with** to play it in Ars Player. You can also make it your default player.

New icons:

- **Diagnose & Fix** now has the wrench, and **Recover Video** has the heartbeat line. In 0.0.1 it was the other way around.
- **Compress**, **Trim & Join**, and **Ars Player** have icons of their own. The player opens with the small play button at the top right, next to minimize.

Fixed:

- Ars no longer hangs when a folder is on a network drive that isn't connected.
- On Windows, a file that you open right after closing Ars no longer gets lost.
- Ars Player no longer needs up to 60 MB more memory for a few seconds after you skip in a video. It also needs less while you watch, when you open a video, and when you move the mouse over it.
- Ars Player needs much less of the processor and the graphics card, most of all while its buttons are on the video. In our test on Windows, that was a tenth of what it was before.
- Skipping in a video is up to twice as fast, and videos open faster.
- **Repeat from here** in the player now works right away and repeats until the end of the video. Before, nothing happened until you also picked where the part ends, and at the end of the video it just stopped.
- On Windows, zooming into a video in the player no longer fails with some graphics cards.
- The buttons of the player no longer stay on the video when the mouse is below the window.
- On Linux, playing a video takes almost half the memory it did before, and less processor time.
- On Linux, **Compress** now gives large videos the quality it promises. **High** once gave a 4K video no more than a 720p one.
- Uninstalling Ars on Windows also removes what Windows had stored about its Start menu shortcuts.

The Windows downloads include FFmpeg with x264 and x265, so as a whole they are under the GPLv3. The source code of Ars stays under the MIT license.

## 0.0.1 - 2026-12-22

The first release of **Ars**, an app for Windows and Linux that takes care of your video files. It has five tools in one window:

- **Rename Videos.** Clean up messy episode and movie names, a whole folder at a time. Pick a ready-made style or make your own, see every new name first, and undo with one click.
- **Change Format.** Turn an MKV into an MP4, MOV, and more in seconds, with no loss of quality. If a video can't go into the format you picked, Ars tells you before it starts.
- **Diagnose & Fix.** Check why a video won't play properly and repair it when possible.
- **Recover Video.** Rescue MP4 and MKV recordings that were cut off or won't open. If one needs a good video from the same camera, Ars looks for it in the same folder.
- **Audio & Subtitles.** Remove or reorder audio and subtitles, choose which language plays first, fix subtitle timing, and add or save subtitle files.

Good to know:

- **Your originals are kept.** The video tools save a new file next to the old one. If you turn on **Replace original**, Ars checks the new file first, then moves the old one to the Recycle Bin or Trash.
- **Private.** No account and no uploads. Everything works offline, with nothing else to install.
- **Make it yours.** Dark and light mode, a compact view, zoom up to 200%, and 11 languages.
- **On Windows,** you can also right-click your videos and open them in Ars.
