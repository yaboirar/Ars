<div align="center">

# How to use Ars

**Five local video tools in one window: clean renaming, lossless format changes, file checks, recovery, and track editing.**

[Home](../README.md) · [Download](https://github.com/yaboirar/Ars/releases/latest) · [Report a problem](https://github.com/yaboirar/Ars/issues)

</div>

---

## Getting around

Each fresh launch opens on a **Welcome screen**. Pick any tool in the left sidebar to begin:

| Sidebar item | What it's for |
| :--- | :--- |
| **Rename Videos** | Contains two tabs: **Files** (pick a folder, preview, filter, and rename) and **Naming rules** (episode/movie patterns, presets, Find & Replace, and detection options) |
| **Change Format** | Remux videos to another container (such as MKV or MP4) without re-encoding |
| **Diagnose & Fix** | Check videos for container or playback problems with Quick scan or cancelable Deep scan, and fix supported issues |
| **Recover Video** | Rebuild truncated or header-damaged MP4/MKV files (with optional reference video support) |
| **Audio & Subtitles** | Reorder tracks, set defaults, drop unwanted tracks, shift subtitle timing, strip subtitle styling/metadata, and add or extract subtitle files |
| **Settings** | Dark/warm light mode, compact mode, interface zoom, language, Windows top-level right-click menu, repair, or uninstall |
| **About** | App info and plain-language FAQ |

Click the info (`i`) icon next to an option in **Rename Videos → Naming rules** to jump straight to its plain-English explanation on the **About** page.

---

## Your first rename

1. On Windows, run **Ars-Setup-0.0.1.exe** (or unzip the portable download and open **Ars.exe**). On Linux, install the `.deb` or unzip the archive and run **ars**.
2. Click **Rename Videos**, then click **Browse**, paste a folder path, or drag and drop a folder into the window.
3. Check the **Show name** box at the top right. Edit it if you want, or click its refresh icon to bring back the name guessed from your folder.
4. Look over the **New filename** column and make sure only the files you want renamed are checked.
5. Click **Rename**. Changed your mind? Click **Undo last batch** to put the old names right back.

Only the filenames change. Your actual videos, audio, and subtitles are never touched.

---

## Media tools & FFmpeg

**Change Format**, **Diagnose & Fix**, **Recover Video**, and **Audio & Subtitles** all run locally on your machine:

- **FFmpeg setup:** If `ffmpeg` and `ffprobe` are already on your system `PATH`, Ars uses them directly. Otherwise, Ars prompts once on first use to download a build into its local `tools` folder and verifies its SHA-256 checksum before extracting.
- **Change Format:** Picks compatible target containers and flags incompatibilities before running. Streams are copied without re-encoding.
- **Diagnose & Fix:** Runs a fast header/container check or a full cancelable **Deep scan** to catch playback, timestamp, or truncated-stream issues and remux/repair supported problems.
- **Recover Video:** Scans damaged MP4 and MKV files to rebuild playable outputs. For MP4 files missing header metadata, you can supply a healthy **reference video** from the same camera or encoder.
- **Audio & Subtitles:** Choose preferred audio and subtitle languages, keep or drop tracks, adjust **Subtitle timing** earlier or later, enable **Plain text subtitles** to strip custom fonts/styling, edit **Extra file info** (titles, tags, chapters), match or add external subtitle files in the same folder, or **Extract subtitles** to disk.
- **Replace original:** Disabled by default so every tool writes a separate output file next to your source. When turned on, Ars writes to a temporary file first, verifies streams and duration against the source, and moves the original to your Recycle Bin (Windows) or Trash (Linux). If sending to the Recycle Bin / Trash is unavailable, Ars leaves the original safely on disk and keeps a warning instead of permanently deleting it.

---

## Right-clicking videos on Windows

Highlight one or more videos in a folder, right-click, and pick **Ars** to open them in **Rename Videos**, **Change Format**, **Diagnose & Fix**, **Recover Video**, or **Audio & Subtitles**. If Ars is already open, those files load into the same window.

- Every video you picked arrives checked, even if Ars needs your help with its episode number. Files without a valid new name won't be renamed until you fill them in.
- Refreshing, filtering, renaming, and undoing stay focused on just the videos you picked. To switch back to a full folder, use **Browse** or drop in a folder.

### Putting it on the main Windows 11 right-click menu

Open **Settings** inside Ars and click **Enable** next to **Top-level right-click menu (Windows Feature)**. Windows may ask for administrator permission to approve the menu add-on. If you cancel, the option stays under **Show more options**.

*(The portable ZIP doesn't add the right-click menu. Use the installer if you want it.)*

---

## Picking and filtering files

| What you want to do | How |
| :--- | :--- |
| Check or uncheck one file | Click its checkbox |
| Check or uncheck highlighted rows | Click **Include**, **Exclude**, or press **Space** |
| Highlight a group of rows | **Shift-click** |
| Highlight specific rows one by one | **Ctrl-click** |
| Highlight every row | **Ctrl+A** |
| Check or clear everything at once | Top checkbox or **Select all / Unselect all** |

**Tip:** Drag the lines between column headers to make columns wider or narrower. Double-click a line to reset it.

### Filtering by video type

Click the funnel icon above the list to show only certain video types (like MKV or MP4). Leaving nothing checked shows **all** supported video types. You can choose which video types appear in that menu under **Rename Videos → Naming rules**.

---

## Customizing how filenames look

Open **Rename Videos → Naming rules**. Episodes and movies each have their own naming box. Edit the pattern, check the live example above it, and click **Apply**.

### Episodes

Your video's file extension (`.mkv`, `.mp4`, etc.) is always kept automatically. Use double brackets (like `[[Quality]]`) if you want literal square brackets around a tag.

| Tag | What it inserts |
| :--- | :--- |
| `[Show]` | Show or anime name from the **Files** tab |
| `[S01E01]` | Season and episode (`S01E09`) |
| `[S01]` / `[S1]` | Two-digit (`01`) or short (`1`) season number |
| `[E01]` / `[E001]` / `[E1]` | Two-digit (`09`), three-digit (`009`), or short (`9`) episode number |
| `[Title]` | Episode title (from the filename or your own edit) |
| `[Year]` | Release year (`2024`) |
| `[Quality]` | Video quality (`1080p`, `4K`) |
| `[Source]` | Video source (`BluRay`, `WEB-DL`) |
| `[Codec]` | Video codec (`HEVC`, `x264`, `AV1`) |
| `[Group]` | Release or fansub group |
| `[01]` | Batch counter (`01`, `02`, `03`) |
| `[Original]` | Original filename (without extension) |

| Preset | Pattern | Example |
| :--- | :--- | :--- |
| **Standard** | `[Show] [S01E01]` | `Frieren S01E09.mkv` |
| **With title** | `[Show] [S01E01] - [Title]` | `Frieren S01E09 - Beyond Journey's End.mkv` |
| **Plex / Jellyfin** | `[Show] - [S01E01] - [Title] [[Quality]]` | `Frieren - S01E09 - Beyond Journey's End [1080p].mkv` |
| **Anime** | `[[Group]] [Show] - [E01] [[Quality]]` | `[SubsPlease] Frieren - 09 [1080p].mkv` |

Right-click any episode and choose **Edit episode title** to type or fix its title.

### Movies

Files with movie naming (or marked manually) use the movie style:

| Tag | What it inserts |
| :--- | :--- |
| `[Title]` | Clean movie title guessed from the filename |
| `[Year]` | Release year (`2024`) |
| `[Quality]` | Video quality (`1080p`, `4K`) |
| `[Source]` | Video source (`BluRay`, `WEB-DL`) |
| `[Codec]` | Video codec (`HEVC`, `x264`, `AV1`) |
| `[Edition]` | Special edition (`Director's Cut`, `Remastered`) |
| `[Part]` | Multi-part label (`Part 1`, `CD1`) |
| `[Group]` | Release or fansub group |
| `[01]` | Batch counter (`01`, `02`, `03`) |
| `[Original]` | Original filename (without extension) |

The default `[Title] ([Year])` turns `Spirited Away (2001) [1080p BluRay].mkv` into `Spirited Away (2001).mkv`.

### Find & Replace

Under **Rename Videos → Naming rules → Find & Replace**, click **+ Add rule** to replace or remove text inside renamed filenames (for example, Find ` ` and Replace with `.` to use dots instead of spaces, or leave the right box blank to remove a word). Rules run in order on both episodes and movies, and the live preview updates as you type. Click **Apply** to save them.

---

## Fixing files Ars couldn't guess

Right-click any file (or several highlighted files):

- **Mark as movie:** use the movie naming style.
- **Mark as episode:** keep any episode numbers Ars already found, and ask you for the starting number for the rest.
- **Use automatic detection:** clear your manual choice.

### What the Status column means

| Status | Meaning |
| :--- | :--- |
| **Ready** | Ready to rename |
| **Title changed** | Only the show title is changing |
| **No change** | Already has the clean name |
| **Done** | Already renamed |
| **Skipped** | Missing an episode number or title (right-click to fill it in) |
| **Name conflict** | Another file would get the exact same name |

---

## Undo, repair, and uninstall

- **Undo last batch** works even if you close and reopen Ars, as long as you haven't moved or renamed those files somewhere else.
- **Settings → Repair Ars** reloads your saved settings and fixes the Windows right-click menu without touching your videos or undo history.
- **Settings → Uninstall Ars** cleanly removes Ars and its saved settings while leaving all of your videos completely untouched.

<details>
<summary><strong>Where settings are saved & font details</strong></summary>

Your settings, custom marks, downloaded FFmpeg tools (if fetched by Ars), and undo history are saved locally in `%LOCALAPPDATA%\Ars` on Windows and in `${XDG_DATA_HOME:-$HOME/.local/share}/ars` on Linux. Don't share those files publicly because they list your local folder paths.

Ars uses the bundled **Allo** font for English and Latin languages, and automatically loads your system font for Hindi, Japanese, Korean, Chinese, and Arabic when you switch languages in **Settings**.

</details>

---

[Back to Ars](../README.md) · [Report a problem](https://github.com/yaboirar/Ars/issues)
