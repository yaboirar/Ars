<div align="center">

# Build from source

**Build Ars, run its checks, and package the app.**

[Home](../README.md) · [Contributing](contributing.md) · [Test results](performance.md) · [Signing](signing.md)

</div>

---

## What you need

| Tool | Purpose |
| :--- | :--- |
| Windows or Linux | Explorer integration and the Windows installer require Windows |
| Stable Rust with edition 2024 support | Builds the app and helpers |
| Windows linker and build tools | GNU tools or Visual Studio C++ build tools for your Rust target |
| NSIS | Packages the Windows installer |
| Windows SDK tools | Needed when building the optional Windows 11 menu identity |
| `curl` and `xz-utils` (Linux) | Fetch the FFmpeg that goes into the portable archive |

The project is tested with Rust `1.99.1+` (`1.100.1` on Linux) and `x86_64-pc-windows-gnu`. Using an MSVC target requires its corresponding Visual Studio build tools.

## Build the app

From the repository folder:

```powershell
cargo build --release --locked --workspace
```

| Output in `target/release` | Purpose |
| :--- | :--- |
| `ars.exe` | Main app (also serves as the EffectCraft helper via `--effectcraft-helper`) |
| `ars-broker.exe` | Separate Explorer menu host |
| `ars_shell.dll` | Shared shell implementation |
| `ars-maintenance.exe` | Installation, cleanup, and editor plugin sync helper |
| `ars_ae.dll` | After Effects plugin (bundled as `plugins\Ars.aex`) |
| `ars_premiere.dll` | Premiere Pro & Media Encoder importer/exporter (bundled as `plugins\ArsPremiere.prm`) |
| `ars_pr_fx.dll` | Premiere Pro & Media Encoder video effects (bundled as `plugins\ArsPremiereEffects.aex`) |

Normal launches share one window per Windows user/session. A later launch forwards its file selection to that window. The handoff uses a message-only Windows window and a named lock, so Windows package identity does not split it into separate app instances. It does not poll the filesystem while idle.

### Startup flags

Open specific files directly into any tool:

```powershell
target\release\ars.exe --files "C:\Videos\Ars S01E01.mkv" "C:\Videos\Recording.mp4"
target\release\ars.exe --remux "C:\Videos\Clip.mkv"
target\release\ars.exe --diagnose "C:\Videos\Clip.mp4"
target\release\ars.exe --recover "C:\Videos\Damaged.mp4"
target\release\ars.exe --tracks "C:\Videos\Episode.mkv"
```

Passing a tool flag with no files (such as `ars --files` from a desktop launcher with an empty `%F` expansion) safely opens Ars normally without an error.

---

## Linux

The Linux build is a native desktop app. The default drawing path does not require a graphics card. X11 and Wayland are enabled; desktop testing covers Ubuntu 24.04 with Xfce on X11.

On Ubuntu 24.04, install stable Rust and these build/runtime libraries:

```sh
sudo apt install build-essential pkg-config libx11-dev libxkbcommon-dev libxkbcommon-x11-0 libwayland-dev libgl1-mesa-dev libegl1-mesa-dev libdbus-1-dev fonts-noto-cjk fonts-noto-core fonts-dejavu-core curl xz-utils
cargo build --release --locked -p ars
cargo test --locked -p ars
cargo clippy --locked -p ars --all-targets -- -D warnings
```

The portable archive and the `.deb` include FFmpeg, checked by checksum. Set `ARS_FFMPEG_DIR` to an unpacked shared build of FFmpeg 9.1, with `bin`, `lib`, and `LICENSE.txt`, to use your own. A build run straight from `target` uses `ffmpeg` from `PATH`, or downloads it.

Run `target/release/ars`, or open selected videos with `--files`, `--remux`, `--diagnose`, `--recover`, or `--tracks` followed by file paths. Later launches pass their files to the existing window. Settings, downloaded tools, and undo history are stored under `${XDG_DATA_HOME:-$HOME/.local/share}/ars`.

Create a portable archive with `sh installer/linux/package.sh`. Extract it, then run `./ars` or `sh install.sh` to add it to your app menu. You can choose another location with `sh install.sh /absolute/install/path`. A custom location may need its `share` folder added to `XDG_DATA_DIRS` for desktop menu discovery. Use `sh uninstall.sh` with the same location to remove installed app files; saved settings and undo history are kept.

The launcher also makes Ars available through compatible file managers' **Open With** choices. The Windows-only Explorer menu and uninstaller are not shown on Linux. Linux archives built on Ubuntu 24.04 require glibc 2.39 or newer, plus `libxkbcommon-x11-0` on X11. Wayland is compiled but has not been tested in a Wayland desktop session.

---

## Build the installer

The Linux packaging script also creates a `.deb` when `dpkg-deb` is available. Install the downloaded file with `sudo apt install ./Ars-0.0.3-linux-amd64.deb`; remove it with `sudo apt remove ars`. Package-managed app files are removed; your saved settings and undo history are kept. The package uses standard system folders. Use the portable installer if you prefer a custom location.

Install [NSIS](https://nsis.sourceforge.io/Download), put `makensis.exe` on PATH, and run:

```powershell
.\installer\build.ps1
```

The installer appears in `dist/`. Its version comes from `Cargo.toml`; registered video types come from `src/containers.rs`. Building does not install the app.

The installer includes FFmpeg. `installer/ffmpeg.ps1` downloads the version pinned at its top once into `target\ffmpeg` and checks its checksum. The tools and the player share it.

| Option | Use |
| :--- | :--- |
| `-TargetDir` | Choose the Cargo output directory |
| `-OutputDir` | Choose where the installer is written |
| `-SkipBuild` | Package binaries already built |
| `-FfmpegDir` | Use a shared build of FFmpeg 9.1 from this folder instead of downloading it |
| `-ModernPackage` | Include the signed Windows 11 menu identity |
| `-ReleaseCertificateThumbprint` | Sign using a verified publisher certificate |
| `-SignTool` | Supply the Windows SDK signing tool path |

### Optional first right-click menu

This needs the Windows SDK and a code-signing certificate in the current user's **My** certificate store. Its subject must match `-Publisher` (default `CN=yaboirar`).

```powershell
.\installer\build-modern.ps1 -SdkBin "C:\path\to\Windows SDK\x64" -TargetDir target -CertificateThumbprint "YOUR_SIGNING_CERTIFICATE_THUMBPRINT"
.\installer\build.ps1 -SkipBuild -TargetDir target -ModernPackage target\modern-integration\Ars.identity.msix
```

The identity package references the externally installed app, so users can still choose an install folder. The installer checks the handler and version, registers the package, and removes it during uninstall.

Windows must trust the signing certificate. A self-signed certificate is for development and works only where its owner explicitly approves trust. Running `build-modern.ps1` without a thumbprint creates an unsigned inspection package that the installer refuses to bundle as signed.

<details>
<summary><strong>Development certificate setup</strong></summary>

For builds with the in-app trust action, export only the public certificate to a `.cer` file. Set `ARS_INTEGRATION_CERT` to its absolute path and rebuild the workspace before building the identity package.

The maintenance helper embeds those public bytes, limiting its trust action to that certificate. Never supply or commit a private key or PFX file. Builds signed by an already-trusted publisher do not need this development trust action.

</details>

For production signing, see the [signing guide](signing.md).

---

## Run the checks

```powershell
cargo fmt --all --check
cargo clippy --workspace --locked --all-targets -- -D warnings
cargo test --workspace --locked
```

The automated activation test launches a second test process and checks that its selection reaches the first process without acquiring another primary lock. It does not control the desktop.

### Performance checks

**Use a dedicated scratch directory.** These commands create disposable fixtures and reports. Never point them at a real media folder.

```powershell
target\release\ars.exe --benchmark C:\Temp\Ars-benchmark
target\release\ars.exe --smoke-test C:\Temp\Ars-smoke
```

| Command | Checks |
| :--- | :--- |
| `--benchmark` | Scanning, previews, rename/undo, and repeated-preview memory samples |
| `--smoke-test` | Interface paths, screenshots, and drawing measurements |
| `--renderer=wgpu` | Earlier DX12 renderer for diagnosis |
| `--renderer=glow` | Earlier OpenGL renderer for diagnosis |
| `--software-rendering` | Earlier DX12 WARP path, not the current default renderer |

Normal startup draws into a CPU pixel buffer without creating a GPU device. The table builds only visible rows, scans and large previews use background workers, and the interface sleeps when idle.

Smoke settings are isolated inside the output directory. Reports include `graphics.json`, `drawing.json`, and `smoke.json`. Restricting a test process to two logical processors limits concurrency; it does not emulate an older CPU, slow disk, or limited RAM. See [measurements and limits](performance.md).

---

[Contributing](contributing.md) · [Signing a release](signing.md) · [Back to Ars](../README.md)
