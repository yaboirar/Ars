<div align="center">

# Third-party notices

**Which licenses apply to the parts included with Ars.**

[Home](../../README.md) · [Code license](../../LICENSE) · [Dependency licenses](dependency-licenses.md)

</div>

---

| Part | Where to find its terms |
| :--- | :--- |
| Ars source code | [MIT license](../../LICENSE) |
| Bundled UI font (Allo v1.2.5) | [SIL Open Font License 1.1](../../assets/fonts/allo/OFL.txt) |
| Supplied Ars artwork | Separate artwork notice below |
| Installer components | [NSIS license notices](https://github.com/yaboirar/Ars/blob/main/installer/NSIS-LICENSE.txt) |
| Rust dependencies and fallback fonts | [Dependency licenses](dependency-licenses.md) |
| FFmpeg | GPLv3 in Windows downloads (`ffmpeg\`), LGPL in Linux downloads. See FFmpeg below |

---

## Installer

The installer uses unmodified NSIS components, including Modern UI, the System plug-in, and the LZMA compression module. Their notices and license terms are in `installer/NSIS-LICENSE.txt` in the source and `NSIS-LICENSE.txt` in the installed app folder. NSIS source is available at https://github.com/kichik/nsis. Ars source remains under its own MIT license.

## Ars artwork

`assets/icon.png` is the Ars logo supplied by the maintainer for use in the app, Linux desktop icon, and public repository; `assets/icon.ico` is generated from it for Windows executables and installers. `assets/welcome-logo.png` is the artwork displayed on the Welcome screen, and `assets/github.png` is the repository icon shown inside the app. No separate artwork license has been specified; the source-code MIT license does not automatically grant additional logo or artwork rights.

## FFmpeg

Ars comes with unmodified [FFmpeg](https://ffmpeg.org) binaries. The MIT license of Ars does not apply to them.

- **Windows downloads (`ffmpeg\`):** one build of FFmpeg 9.1 from [FFmpeg-Builds/FFmpeg-Builds](https://github.com/FFmpeg-Builds/FFmpeg-Builds) (`ffmpeg-n9.1-60-g6e8d120833-win64-gpl-shared-9.1.zip`, SHA-256 `44a9442aef1c470442d1fbf93a0ed764ad72365a49dfa2994f9b4637dc59f9cc`). The tools run its programs `ffmpeg.exe` and `ffprobe.exe`. The player loads its libraries (`avcodec-63.dll`, `avformat-63.dll`, `avutil-61.dll`, `swresample-7.dll`) into Ars. It is under the **GNU General Public License, version 3**, because it includes the x264 and x265 encoders. The license is in `ffmpeg\LICENSE.txt` and `docs\licenses\FFmpeg-GPLv3.txt`. You may replace the files with another build of FFmpeg 9.1.
- **The Windows downloads as a whole** are therefore under the GPLv3 as well. The source code of Ars itself stays under the MIT license.
- **Source code:** [Ars](https://github.com/yaboirar/Ars), [FFmpeg at commit `6e8d120833`](https://github.com/FFmpeg/FFmpeg/tree/6e8d120833), and [the scripts of that build](https://github.com/FFmpeg-Builds/FFmpeg-Builds/tree/autobuild-2026-12-25-12-42), which name the source of everything in it.
- **Linux downloads (`ffmpeg/` and `lib/`, or `/usr/lib/ars` after installing):** the same version of FFmpeg from the same place, without x264 and x265 (`ffmpeg-n9.1-60-g6e8d120833-linux64-lgpl-shared-9.1.tar.xz`, SHA-256 `6bb9376c0b257d9d3f92e9ad02e408da405c5bc00eade7fa51a37133040edb59`). The tools run its programs, and the player loads its libraries into Ars. It is under the **GNU Lesser General Public License, version 3**. The license is in `ffmpeg/LICENSE.txt`. You may replace the files with another build of FFmpeg 9.1.

If `ffmpeg.exe` or `ffprobe.exe` is missing, Ars uses FFmpeg from `PATH`, or downloads FFmpeg 9.1 essentials from [GyanD/codexffmpeg](https://github.com/GyanD/codexffmpeg) (GPLv3) and checks its SHA-256 checksum. If the libraries are missing, the player uses `ffmpeg.exe`.

## Fonts

Ars embeds four static OpenType weights of **Allo v1.2.5** (`Allo-Regular.otf`, `Allo-SemiBold.otf`, `Allo-Bold.otf`, and `Allo-ExtraBold.otf`, Text optical size, Friendly roundness `ROND=50`) from https://github.com/joshpuckett/allo for its Latin UI typography and brand wordmark, plus two static sharp subtitle instances instantiated from `AlloVariable.ttf` (`Allo-Sharp-Regular.ttf` at `wght=450, ROND=0, opsz=20` and `Allo-Sharp-Bold.ttf` at `wght=700, ROND=0, opsz=20`, source SHA-256 `57288cb3d84ea5646abbe4b0402baa81bfab62f83b41dfd9819e0b8b4746bb0e`).

- Copyright 2026 Josh Puckett (https://joshpuckett.me)
- Copyright (c) 2016 The Inter Project Authors (https://github.com/rsms/inter)
- Licensed under the **SIL Open Font License, Version 1.1**: see `assets/fonts/allo/OFL.txt` in the source repository and `docs/licenses/Allo-OFL.txt` in installed packages (also available at https://openfontlicense.org).

Cyrillic, Devanagari (Hindi), CJK, and Arabic interfaces fall back to egui's bundled fallback fonts and suitable installed system fonts loaded only when selected. No Windows, Noto, Liberation, or DejaVu font file is included in the project or executable. Installed system fonts remain subject to their own licenses.

## Rust dependencies

Dependencies and bundled fallback fonts retain their upstream licenses. See `Cargo.lock` for exact dependency versions and each upstream package's license files. The project's MIT license does not replace those licenses. The Windows and Linux dependency notices from this locked build are collected in [dependency licenses](dependency-licenses.md); review upstream terms when changing dependencies or distribution targets.

---

[Back to Ars](../../README.md) · [Contributing assets](../contributing.md#licenses-and-assets)
