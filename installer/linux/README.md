# Ars for Linux

Extract the archive and open `ars`. Ars includes five local tools: Rename Videos, Change Format (lossless remuxing), Diagnose & Fix, Recover Video, and Audio & Subtitles. Rename changes only filenames; media tools write to a temporary file first and keep originals untouched unless you turn on Replace original. FFmpeg is used from your system if installed, or downloaded on first use with checksum verification (requires `curl` and `xz-utils`).

To add Ars to your app menu, open a terminal in this folder and run:

```sh
sh install.sh
```

Choose a different location with `sh install.sh /absolute/install/path`. No administrator permission is needed. A custom location may need its `share` folder added to `XDG_DATA_DIRS` for the app menu to find it.

Compatible file managers can open selected videos using **Open With > Ars**. You can also run `./ars --files /path/to/video.mkv`.

This x86-64 build requires glibc 2.39 or newer. On Ubuntu 24.04 with X11, install missing runtime libraries with `sudo apt install libxkbcommon-x11-0 libwayland-client0 libegl1 libgl1`. A graphical desktop is required. The default drawing mode does not require a graphics card.

For Japanese, Korean, or Chinese text, install `fonts-noto-cjk`. For Hindi text, install `fonts-noto-core`. The `.deb` recommends these automatically. Arabic and Russian can use `fonts-dejavu-core`. Ars loads the extra font only when you choose its language.

Run `sh uninstall.sh` with the same install location to remove the installed files. Settings and undo history are kept in `${XDG_DATA_HOME:-$HOME/.local/share}/ars`.

Source, help, and updates: https://github.com/yaboirar/Ars

Code licenses are included under `licenses`. The supplied logo has separate terms in `third-party-notices.md`.
