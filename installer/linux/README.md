# Ars for Linux

Unpack the download and open `ars`. It has a video player and eight tools: Rename Videos, Change Format, Compress, Trim & Join, Crop, Diagnose & Fix, Recover Video, and Audio & Subtitles. Your original videos are kept unless you turn on **Replace original**.

To add Ars to your app menu, open a terminal in this folder and run:

```sh
sh install.sh
```

You don't need administrator permission. To install somewhere else, use `sh install.sh /full/path/to/folder`. If Ars then doesn't show up in your app menu, add that folder's `share` folder to `XDG_DATA_DIRS`.

You can also right-click videos in most file managers and choose **Open With > Ars**, or run `./ars --files /path/to/video.mkv`.

Ars needs a 64-bit Intel or AMD computer with a desktop, on Ubuntu 24.04 or newer, or another Linux with glibc 2.39 or newer. If it doesn't open, install the parts it may be missing:

```sh
sudo apt install libxkbcommon-x11-0 libwayland-client0 libegl1 libgl1
```

For Japanese, Korean, or Chinese text, install `fonts-noto-cjk`. For Hindi text, install `fonts-noto-core`. For Arabic or Russian, install `fonts-dejavu-core`. The `.deb` normally installs these for you.

To remove Ars, run `sh uninstall.sh`. If you installed it somewhere else, add that same folder at the end. Your settings and undo history stay in `${XDG_DATA_HOME:-$HOME/.local/share}/ars`.

Source, help, and updates: https://github.com/yaboirar/Ars

Code licenses are included under `licenses`. The supplied logo has separate terms in `third-party-notices.md`.
