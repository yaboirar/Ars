<div align="center">

# Test results

**Measured behavior, security model, and dependency audit for Ars 0.0.1.**

[Home](../README.md) · [Build and reproduce](building.md) · [Changelog](changelog.md)

</div>

---

## 0.0.1: Windows verification (22 December 2026)

Measured on Windows with the release build (`target\release\ars.exe`, CPU pixel-buffer default renderer, no GPU device created), using isolated disposable fixture folders and settings.

### Engine benchmark (`--benchmark`)

| Workload | Result |
| :--- | ---: |
| Scan 2,000 disposable video filenames | 4.95 ms |
| Preview 10,000 filenames | 75.93 ms |
| Preview 50,000 filenames | 339.28 ms |
| Rename and undo 500 disposable files | 1,241.13 ms |
| Private bytes after warm-up (10,000-file preview) | 17.20 MiB (18,038,784 B) |
| Private bytes after 30 repeated previews | 17.59 MiB (18,444,288 B) |
| Last 30 private-byte sample range | 16.68–17.59 MiB (bounded) |

### Smoke test (`--smoke-test`)

| Metric | Result |
| :--- | :--- |
| Renderer / backend | `Native pixel buffer` / `CPU rasterizer` (`type: Cpu`) |
| Total frames / measured drawn frames | 174 / 173 |
| Mean full frame time | 2.34 ms |
| 95th-percentile full frame time | 4.44 ms |
| Cold worst frame time | 180.50 ms |
| Mean UI work per frame | 1.63 ms |
| Fixture files / max visible rows built at once | 502 / 16 |
| Idle repaints in 1.8 s check | 1 |
| Native maximize & restore check | Verified (`true`) |
| Minimum window (`480x360`) count label | Shows `502 files` cleanly without mid-character clipping |
| Screenshots captured | 8 (full-size `home.png`, `light.png`, `settings.png`, `naming-rules.png` at `1080x740`) |

### Automated checks passed

- `cargo fmt --all --check`: passed
- `cargo clippy --workspace --all-targets --locked -- -D warnings`: passed (0 warnings)
- `cargo test --workspace --locked` (22 December 2026), once with FFmpeg 9.1, the version Ars ships, and once with FFmpeg 8.0: **180 passed, 0 failed, 1 ignored** each (`ars`: 169 passed / 1 ignored helper; `ars-maintenance`: 10 passed; `ars-shell`: 1 passed). Tests that need FFmpeg are skipped when it is not installed.

---

## 0.0.1: Linux Box verification (21 December 2026)

Tested in the Box cloud computer: Ubuntu 24.04.5 LTS, Xfce on X11 (`1280x800`), 4 logical processors, 7.7 GiB RAM, Rust `1.100.1`, default CPU pixel-buffer renderer (`0` `/dev/dri/*` GPU file descriptors). All benchmark, smoke, and live GUI workloads were pinned to **two CPU threads** (`taskset -c 0,1`). These results are older than the current code: since then the downloads include FFmpeg, so they are larger.

### Active X11 workloads (300 disposable `.mkv` files)

| Workload | Elapsed | Peak app RSS | Avg CPU (% of 1 core) |
| :--- | ---: | ---: | ---: |
| Idle with 300 files | 6.00 s | 24.47 MiB | 0.00% |
| Dragging the window | 2.58 s | 24.47 MiB | 0.78% |
| Repeated resizing | 2.63 s | 24.67 MiB | 1.52% |
| Scrolling 300 files | 10.10 s | 24.67 MiB | 6.14% |
| Rename 300 files, then Undo | 5.66 s | 24.96 MiB | 0.88% |

All 300 files renamed (`300/300`) and restored cleanly with exact filename set match (`true`) and **300/300 matching SHA-256 digests**. Memory is resident set size (RSS) sampled every 50 ms; CPU is user+kernel time divided by elapsed time (`100%` = one full core).

### Linux engine benchmark (`--benchmark`, 2 cores)

| Workload | Result |
| :--- | ---: |
| Scan 2,000 disposable video filenames | 8.71 ms |
| Preview 10,000 filenames | 38.51 ms |
| Preview 50,000 filenames | 183.82 ms |
| Rename and undo 500 disposable files | 41.25 ms |
| Private bytes after warm-up (10,000-file preview) | 39.52 MiB (41,439,232 B) |
| Private bytes after 30 repeated previews | 39.52 MiB (41,439,232 B, **0 B growth**) |

### Linux smoke test (`--smoke-test`, 2 cores, X11 `:0`)

| Metric | Result |
| :--- | :--- |
| Renderer / backend | `Native pixel buffer` / `CPU rasterizer` (`type: Cpu`) |
| Total frames / measured drawn frames | 158 / 157 |
| Mean / p95 / max full frame time | 2.01 ms / 6.22 ms / 21.72 ms |
| Mean UI work per frame | 0.60 ms |
| Fixture files / max visible rows | 502 / 9 |
| Idle repaints in 1.8 s check | 1 |
| Window title / screenshots | `"Ars"` / 8 |

*(The smoke report field `maximized_restore_verified` is `false` on Linux because that check probes the Windows-specific drag restore helper.)*

### Linux checks, packaging, IPC & FFmpeg URL

- `cargo fmt --all --check`: passed
- `cargo clippy -p ars --all-targets --locked -- -D warnings`: passed (0 warnings)
- `cargo test -p ars --locked -- --test-threads=4`: **123 passed, 0 failed, 0 ignored**
- `ldd target/release/ars` links only `libgcc_s.so.1`, `libm.so.6`, `libc.so.6`; X11/Wayland/xkbcommon/EGL/GL libraries are dynamically loaded at runtime and declared in `installer/linux/package.sh` `Depends:`.
- `ARS_SKIP_BUILD=1 sh installer/linux/package.sh` produced `Ars-v0.0.1-linux-x86_64.tar.gz` (`8.3M`) and `Ars-0.0.1-linux-amd64.deb` (`6.5M`, `6,729,860 B`).
- Portable `.tar.gz` install and uninstall succeeded in a path with spaces (`/tmp/ars test install`); `ars`, `ars.desktop`, and `ars.png` were cleanly removed.
- `.deb` install and remove succeeded via `sudo apt-get install` / `remove`.
- Empty `ars --files` launch (desktop `%F` expansion case) opened cleanly (`"Ars"`, `1080x740`, `0` stderr bytes, `0` `/dev/dri/*` FDs, `22.02 MiB` RSS).
- Runtime permissions verified: `700` on `/tmp/ars-xdg-run/ars`, `600` on `instance.sock`, `600` on `instance.lock`.
- Single-instance IPC handoff (`--files "/tmp/ars-ipc-test/Episode 01.mkv"`) exited `0` and kept the primary PID alive (`23.15 MiB` RSS).
- FFmpeg download URL (`ffmpeg-n8.1-latest-linux64-lgpl-8.1.tar.xz`) returned `HTTP 302` and matched `checksums.sha256` (`ff8af85fc53d3d9132056d3245cb528e4e4fd811821870af4de0ba3997773643`).

Wayland is compiled in but has not been tested in a Wayland desktop session. Restricting CPU affinity to 2 threads does not emulate every older CPU, slow disk, or display driver.

---

## How the app keeps work bounded

- Directory scans, large rename previews, FFmpeg probes, deep scans, recovery, and track operations run off the UI thread; stale preview results are discarded.
- File rows are virtualized (at most 16 rows built at once in the 502-file smoke test).
- Cached directory listings (`dir_entries_cache`) are pruned after folder collection and list clears, and reused for remux collision planning to avoid UI-thread disk stats.
- Subprocess stdout buffering is capped at `16 MiB` and uses progressive `try_wait()` backoff (`2 ms -> 5 ms -> 15 ms -> 50 ms`).
- The default renderer draws into a CPU pixel buffer without creating a GPU device. Diagnostic flags (`--renderer=wgpu`, `--renderer=glow`, `--software-rendering`) remain available for troubleshooting.
- Language dictionaries and Arabic shaping are prepared once; script-specific system fonts load only when that language is selected.
- UI transitions are instant and idle windows stay asleep after animations finish.

---

## Security review

- **Safe renaming & undo:** Format indexes are parsed from fixed, separate episode and movie allowlists. Directory scans do not follow symlinks. Rename batches validate destinations and collisions before editing files and persist a recovery journal for undo.
- **Safe media output & Trash/Recycle Bin:** All four media tools leave original files untouched by default. Optional **Replace original** writes to a temp file next to the source, verifies that every track is readable and the duration matches, and refuses silent permanent deletion if the Recycle Bin / Trash cannot accept the file. Linux Trash handling enforces `0o700` private directories (rejecting symlinks), atomic `create_new(true)` (`0o600`) `.trashinfo` creation, raw-byte percent-encoding, and explicit cross-device (`EXDEV`) errors.
- **FFmpeg lookup & download hardening:** Empty and relative `PATH` entries are ignored, so an `ffmpeg.exe` in the current folder is never run. On Windows, `curl`, `tar`, and Explorer are started by their full system path. Trial rebuilds in Recover Video go into a new private folder. `curl` uses `--tlsv1.2`, `--max-filesize` (`1 MiB` checksums, `256 MiB` archive), and `--` before URLs. Target directories reject symlinks/junctions. Archives are pre-validated with `tar -tf` against absolute/traversal paths and extracted with `--no-same-owner --no-same-permissions` on Linux; replacement uses `0o755` atomic renames on Linux and `.bak` rollback on Windows.
- **Subprocess & language-tag sanitization:** `ffmpeg`/`ffprobe` invocations pass explicit argument lists, restrict protocols/formats, and sanitize track language tags (`sanitize_language_tag`: ASCII alphanumeric/`-`/`_`, max 16 chars, rejects empty/`und`/traversal/control chars) before writing metadata or output filenames. `open_containing_folder` opens only real directories with null stdio and never launches files.
- **Binary parser bounds:** AAC ADTS/ADTS-element parsing caps `MAX_ELEMENTS = 32`. MP4/MOV recovery uses checked `usize::try_from`, bounds-checks `esds`/`stsz`, avoids panicking `.unwrap()` calls, caps `scan_mdat` at `5,000,000` samples, clamps `mvhd_dur` to `u64::MAX`, and falls back to `"mkv"` for unsupported/read-only container extensions.
- **Single-instance IPC & elevation:** CLI startup validation rejects empty `--files`/`--remux`/`--diagnose`/`--recover`/`--tracks` arguments and validates IPC bounds (`1..=10,000` files, non-empty paths, per-user directory, symlink rejection, single-use consumption). Linux IPC sockets use `0o600` permissions inside `0o700` runtime directories. Windows elevation (`src/elevation.rs`) restricts actions to a 2-command allowlist and verifies the sibling regular file `ars-maintenance.exe` (rejecting symlinks/reparse points). Menu hosts inherit no parent handles and never run inside Explorer.

### Dependency audit (OSV API, 21 December 2026)

Queried all **380** `crates.io` registry packages in `Cargo.lock` against `https://api.osv.dev/v1/querybatch`.

The initial check found 5 patch-fixable advisories across 3 crates (`rustix@1.1.5`: `RUSTSEC-2026-0486`; `url@2.5.8`: `RUSTSEC-2026-0592`; `serde_json@1.0.154`: `RUSTSEC-2026-0649`, `RUSTSEC-2026-0650`, `RUSTSEC-2026-0659`). Those crates were updated in place via `cargo update -p rustix@1.1.5 -p serde_json -p url` (`rustix 1.1.6`, `serde_json 1.0.157`, `url 2.5.9`, `form_urlencoded 1.2.3`).

Re-running OSV across all **380** `crates.io` packages returned **0 vulnerability advisories** and only the following **4 unmaintained-crate informational notices**:

- [ttf-parser 0.25.1: RUSTSEC-2026-0192](https://rustsec.org/advisories/RUSTSEC-2026-0192.html): unmaintained font parser pulled in by the UI dependency chain.
- [zbus_names 4.3.5: RUSTSEC-2026-0371](https://rustsec.org/advisories/RUSTSEC-2026-0371.html), [zvariant 5.15.1: RUSTSEC-2026-0370](https://rustsec.org/advisories/RUSTSEC-2026-0370.html), and [zvariant_derive 5.15.1: RUSTSEC-2026-0372](https://rustsec.org/advisories/RUSTSEC-2026-0372.html): standalone crates marked unmaintained after merging upstream (Linux-side lockfile dependencies).

Advisory checks cannot establish the absence of undiscovered vulnerabilities. The local development certificate remains opt-in; Windows security policy is not weakened.

---

## Reproduce

```powershell
target\release\ars.exe --benchmark <isolated-directory>
target\release\ars.exe --smoke-test <isolated-directory>
```

Never point `--benchmark` or `--smoke-test` at a real media folder.

---

[Build guide](building.md) · [Report a problem](https://github.com/yaboirar/Ars/issues) · [Back to Ars](../README.md)
