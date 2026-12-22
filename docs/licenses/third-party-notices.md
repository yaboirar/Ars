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
| FFmpeg | GPLv3 in the Windows downloads, LGPL in the Linux archive. See FFmpeg below |

---

## Installer

The installer uses unmodified NSIS components, including Modern UI, the System plug-in, and the LZMA compression module. Their notices and license terms are in `installer/NSIS-LICENSE.txt` in the source and `NSIS-LICENSE.txt` in the installed app folder. NSIS source is available at https://github.com/kichik/nsis. Ars source remains under its own MIT license.

## Ars artwork

`assets/icon.png` is the Ars logo supplied by the maintainer for use in the app, Linux desktop icon, and public repository; `assets/icon.ico` is generated from it for Windows executables and installers. `assets/welcome-logo.png` is the artwork displayed on the Welcome screen, and `assets/github.png` is the repository icon shown inside the app. No separate artwork license has been specified; the source-code MIT license does not automatically grant additional logo or artwork rights.

## FFmpeg

Ars runs [FFmpeg](https://ffmpeg.org) as a separate program and does not link to it. The unmodified programs are in the `ffmpeg` folder of the app (`/usr/lib/ars/ffmpeg` for the `.deb`), together with their license.

- **Windows downloads:** FFmpeg 9.1 essentials from [GyanD/codexffmpeg](https://github.com/GyanD/codexffmpeg), under the **GNU General Public License, version 3**. Source code: https://github.com/FFmpeg/FFmpeg, with build details in the release at that address.
- **Linux downloads:** the LGPL build from [FFmpeg-Builds/FFmpeg-Builds](https://github.com/FFmpeg-Builds/FFmpeg-Builds), which also has its build scripts and sources.

If those programs are missing, Ars uses FFmpeg from `PATH`, or downloads the same builds and checks their SHA-256 checksum. The MIT license of Ars does not apply to FFmpeg.

## Fonts

Ars embeds four static OpenType weights of **Allo v1.2.5** (`Allo-Regular.otf`, `Allo-SemiBold.otf`, `Allo-Bold.otf`, and `Allo-ExtraBold.otf`, Text optical size, Friendly roundness `ROND=50`) from https://github.com/joshpuckett/allo for its Latin UI typography and brand wordmark.

- Copyright 2026 Josh Puckett (https://joshpuckett.me)
- Copyright (c) 2016 The Inter Project Authors (https://github.com/rsms/inter)
- Licensed under the **SIL Open Font License, Version 1.1**: see `assets/fonts/allo/OFL.txt` in the source repository and `docs/licenses/Allo-OFL.txt` in installed packages (also available at https://openfontlicense.org).

Cyrillic, Devanagari (Hindi), CJK, and Arabic interfaces fall back to egui's bundled fallback fonts and suitable installed system fonts loaded only when selected. No Windows, LEMON MILK, Noto, Liberation, or DejaVu font file is included in the project or executable. Installed system fonts remain subject to their own licenses.

## Rust dependencies

Dependencies and bundled fallback fonts retain their upstream licenses. See `Cargo.lock` for exact dependency versions and each upstream package's license files. The project's MIT license does not replace those licenses. The Windows and Linux dependency notices from this locked build are collected in [dependency licenses](dependency-licenses.md); review upstream terms when changing dependencies or distribution targets.

---

[Back to Ars](../../README.md) · [Contributing assets](../contributing.md#licenses-and-assets)
