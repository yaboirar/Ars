<div align="center">

# How to use Ars

**Rename, convert, fix, and recover your videos, and change their audio and subtitles.**

[Home](../README.md) · [Download](https://github.com/yaboirar/Ars/releases/latest) · [Report a problem](https://github.com/yaboirar/Ars/issues)

</div>

---

## Getting around

Each fresh launch opens on a **Welcome screen**. Pick any tool in the left sidebar to begin:

| Sidebar item | What it's for |
| :--- | :--- |
| **Rename Videos** | Clean up filenames. **Files** is where you pick and rename videos. **Naming rules** is where you choose how the new names look |
| **Change Format** | Turn a video into another type, such as MKV to MP4, with no loss of quality |
| **Compress** | Shrink a video with H.264, H.265, or AV1, optional GPU acceleration, and a target size estimate |
| **Trim & Join** | Cut out or keep part of a video, or join several clips together |
| **Crop** | Auto-detect and remove black bars, or reframe with **Crop**, **Fill**, or **Fit** |
| **Diagnose & Fix** | Find out why a video won't play properly, and repair it when possible |
| **Recover Video** | Rescue MP4 and MKV videos that were cut off or won't open |
| **Audio & Subtitles** | Remove or reorder audio and subtitles, choose which language plays first, fix subtitle timing, and add or save subtitle files |
| **Settings** | Dark or light mode, compact view, zoom, language, the Windows right-click menu, updates, video editor plugins (Windows), repair, and uninstall |
| **About** | App info and answers to common questions |

Click the info (`i`) icon next to an option in **Rename Videos → Naming rules** to read what it does on the **About** page.

---

## Your first rename

1. On Windows, run **Ars-Setup-0.0.3.exe** (or unzip the no-install download and open **Ars.exe**). On Linux, install the `.deb` or unzip the archive and run **ars**.
2. Click **Rename Videos**, then click **Browse**, paste a folder path, or drag and drop a folder into the window.
3. Check the **Show name** box. Edit it if you want, or click its refresh icon to bring back the name guessed from your folder. **Name style** next to it changes how the new names look.
4. Look over the **New filename** column and make sure only the files you want renamed are checked.
5. Click **Rename**. Changed your mind? Click **Undo last batch** to put the old names right back.

Only the filenames change. Your actual videos, audio, and subtitles are never touched.

---

## The video tools

**Change Format**, **Diagnose & Fix**, and **Audio & Subtitles** share one list of videos, so you only add them once. Each file has a checkbox, and the button works on the checked files.

- **Change Format:** Pick a format and click **Convert**. The picture and sound are kept exactly as they are, so it takes seconds and nothing gets worse. Files already in that format are skipped. Some formats can't hold every kind of video. When that happens, Ars tells you why before it starts.
- **Compress:** Pick **High**, **Medium**, **Small**, or **Target**, choose **H.264**, **H.265**, or **AV1**, and toggle **Hardware acceleration** (NVIDIA NVENC, Intel QSV, or AMD AMF, with CPU fallback) before encoding. Ars shows a sample-calibrated size estimate right away.
- **Trim & Join:** Mark the in and out points on the filmstrip to keep or cut a section, or switch to **Join** to combine multiple clips. **Fast** copies streams with no re-encoding; **Exact** cuts frame-accurately.
- **Crop:** Click **Auto-detect** to find letterbox and pillarbox black bars, fine-tune **Top**, **Bottom**, **Left**, and **Right** pixels over the live preview, and pick **Crop** (remove bars), **Fill** (stretch without cutting off content), or **Fit** (preserve aspect ratio).
- **Diagnose & Fix:** Ars does a quick check when you add a video. A **Deep Scan** goes through the whole video to find hidden damage. It takes longer, and you can cancel it at any time. If something can be repaired, click **Fix**.
- **Recover Video:** Drop in the broken video and Ars rebuilds what it can. Some need a good video from the same camera to copy from. Ars looks for one in the same folder, and only shows **Add video** if there is none.
- **Audio & Subtitles:** Untick what you don't want, and choose which audio and subtitles play by default. You can also make subtitles appear earlier or later, turn fancy subtitles into plain text, add a subtitle file, or save the subtitles as separate files. **All files** does the same to every checked video.
- **Replace original:** This is off, so every tool saves a new file next to the old one. If you turn it on, Ars checks that the new file is complete, then moves the old one to the Recycle Bin (Windows) or Trash (Linux). If that isn't possible, the old file stays where it is and Ars tells you.

---

## Right-clicking videos on Windows

Highlight one or more videos in a folder, right-click, and pick **Ars** to open them in **Rename Videos**, **Change Format**, **Diagnose & Fix**, **Recover Video**, or **Audio & Subtitles**. If Ars is already open, those files load into the same window.

- Every video you picked arrives checked, even if Ars needs your help with its episode number. Files without a valid new name won't be renamed until you fill them in.
- Refreshing, filtering, renaming, and undoing stay focused on just the videos you picked. To switch back to a full folder, use **Browse** or drop in a folder.

### Putting it on the main Windows 11 right-click menu

Open **Settings** inside Ars and click **Turn on** next to **Ars in the right-click menu**. Windows may ask for your permission. If you cancel, the option stays under **Show more options**.

*(The no-install ZIP doesn't add the right-click menu. Use the installer if you want it.)*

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
| **Season guessed** | No season was found, so Ars uses your **Default season number** |
| **Title changed** | Only the show title is changing |
| **Movie** | Ready to rename with the movie style |
| **No change** | Already has the clean name |
| **Done** | Already renamed |
| **Needs input** | The show name is empty or can't be used |
| **Skipped** | Missing an episode number or title, or the season isn't clear (right-click to fill it in) |
| **Name conflict** | Another file would get the exact same name |

---

## Undo, repair, and uninstall

- **Undo last batch** works even if you close and reopen Ars, as long as you haven't moved or renamed those files somewhere else.
- **Settings → Updates** checks GitHub Releases over HTTPS for new versions and lets you turn automatic checks on or off.
- **Settings → Video editors** (Windows) installs, updates, or removes Ars's bundled pure-Rust plugins offline for **After Effects** (`Ars.aex`), **Premiere Pro & Media Encoder** (`ArsPremiere.prm` + `ArsPremiereEffects.aex`), and **EffectCraft** (`effectcraft-helper-ars.exe`).
- **Settings → Repair Ars** reloads your saved settings and fixes the Windows right-click menu without touching your videos or undo history.
- **Settings → Uninstall Ars** cleanly removes Ars and its saved settings while leaving all of your videos completely untouched.

<details>
<summary><strong>Where settings are saved & font details</strong></summary>

Your settings, custom marks, and undo history are saved locally in `%LOCALAPPDATA%\Ars` on Windows and in `${XDG_DATA_HOME:-$HOME/.local/share}/ars` on Linux. Don't share those files publicly because they list your local folder paths.

Ars uses the bundled **Allo** font for English and Latin languages, and automatically loads your system font for Hindi, Japanese, Korean, Chinese, and Arabic when you switch languages in **Settings**.

</details>

---

[Back to Ars](../README.md) · [Report a problem](https://github.com/yaboirar/Ars/issues)
