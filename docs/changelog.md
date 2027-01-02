<div align="center">

# What's new in Ars

Plain-English notes for every release.

[Home](../README.md) · [Latest download](https://github.com/yaboirar/Ars/releases/latest) · [How to use](usage.md)

</div>

---

## 0.0.3 - 2026-12-31

Ars now crops black bars, compresses videos faster on your graphics card, alerts you when a new version is out, and works straight inside After Effects, Premiere Pro, Media Encoder, and EffectCraft on Windows.

New tools and features:

- **Crop.** Find and remove black bars automatically, fine-tune each edge on a live preview, and save as **Crop**, **Fill**, or **Fit**.
- **Faster Compress.** Pick **H.264**, **H.265**, or **AV1**, turn on graphics-card encoding (NVIDIA, Intel, or AMD, falling back to your processor if needed), and see a close size estimate before you start.
- **Update alerts.** Ars can check for new releases for you and let you know when one is ready, under **Settings -> Updates**.
- **Video editor plugins (Windows).** Bundled inside Ars and installed offline from **Settings -> Video editors**:
  - **After Effects:** Open MKV, WebM, FLV, TS, and more directly; switch or mix audio tracks, add subtitles, and crop black bars from the `Ars` panel; export faster with `Ars Render` (MP4, WebM, MKV, MOV, GIF).
  - **Premiere Pro & Media Encoder:** Open MKV, WebM, and multi-audio clips directly, export with `Ars Render`, and use **Ars Subtitles** and **Ars Black Bar Crop** effects.
  - **EffectCraft:** Built-in **Ars Black Bar Crop** and **Ars Subtitles** effects.

Fixed and improved:

- Lighter on memory, processor, and graphics card across the Ars app and every editor plugin — background tasks stay out of the way so your computer stays responsive, and video previews use your graphics card memory when available (and stay light on laptops without one).
- After Effects subtitles now let you double-click and style individual words, pick from all your installed fonts A–Z, sync Character styles across every line with one click, and keep text centered without freezing or losing your selection.
- Japanese, Korean, and Chinese subtitles now display and wrap cleanly across After Effects, Premiere Pro, and EffectCraft.
- Switching clips in Trim & Join is faster, previews use less memory, and Premiere Pro exports keep accurate colors and audio sync.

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
