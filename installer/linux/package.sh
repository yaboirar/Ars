#!/bin/sh
set -eu
root=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
cd "$root"
if [ "${ARS_SKIP_BUILD:-0}" != 1 ]; then
    cargo build --release --locked -p ars
fi
version=$(sed -n 's/^version = "\([^"]*\)"/\1/p' Cargo.toml | head -1 | tr -d '\r')
name="Ars-v${version}-linux-$(uname -m)"
stage=$(mktemp -d)
trap 'rm -rf -- "$stage"' EXIT HUP INT TERM
mkdir -p "$stage/$name/ffmpeg" "$stage/$name/lib" dist
# Both downloads bring FFmpeg along: two small programs, and the libraries that they and the player
# share. It is the same version as on Windows. To update it, change the folder, the build and both
# checksums, and look at src/media/playback/native/ffi.rs, which only fits this version.
if [ -z "${ARS_FFMPEG_DIR:-}" ]; then
    folder=autobuild-2026-12-25-12-42
    build=ffmpeg-n9.1-60-g6e8d120833
    case "$(uname -m)" in
        x86_64)
            kind=linux64
            sum=6bb9376c0b257d9d3f92e9ad02e408da405c5bc00eade7fa51a37133040edb59 ;;
        aarch64)
            kind=linuxarm64
            sum=91ab1411354b0dae500e6dd2e4102c7042dd5e96340bbd2ab8cabca741c2f5bd ;;
        *) echo "No FFmpeg build for $(uname -m)." >&2; exit 1 ;;
    esac
    archive="$build-$kind-lgpl-shared-9.1.tar.xz"
    curl -fsSL --proto '=https' --proto-redir '=https' --retry 3 -o "$stage/$archive" \
        "https://github.com/FFmpeg-Builds/FFmpeg-Builds/releases/download/$folder/$archive"
    printf '%s  %s\n' "$sum" "$stage/$archive" | sha256sum -c -
    ARS_FFMPEG_DIR="$stage/unpacked"
    mkdir "$ARS_FFMPEG_DIR"
    tar -xJf "$stage/$archive" -C "$ARS_FFMPEG_DIR" --strip-components=1
fi
install -m755 "$ARS_FFMPEG_DIR/bin/ffmpeg" "$ARS_FFMPEG_DIR/bin/ffprobe" "$stage/$name/ffmpeg/"
install -m644 "$ARS_FFMPEG_DIR/LICENSE.txt" "$stage/$name/ffmpeg/LICENSE.txt"
# The programs look for them in ../lib.
for library in avcodec.so.63 avdevice.so.63 avfilter.so.12 avformat.so.63 avutil.so.61 \
    swresample.so.7 swscale.so.10; do
    install -m644 "$ARS_FFMPEG_DIR/lib/lib$library" "$stage/$name/lib/"
done
cp "${CARGO_TARGET_DIR:-target}/release/ars" "$stage/$name/"
cp assets/icon.png LICENSE installer/linux/install.sh installer/linux/uninstall.sh "$stage/$name/"
cp installer/linux/README.md "$stage/$name/README.md"
cp -R docs/licenses "$stage/$name/licenses"
cp assets/fonts/allo/OFL.txt "$stage/$name/licenses/Allo-OFL.txt"
cp docs/licenses/third-party-notices.md "$stage/$name/third-party-notices.md"
tar -czf "dist/$name.tar.gz" -C "$stage" "$name"
printf '%s\n' "$root/dist/$name.tar.gz"
if command -v dpkg-deb >/dev/null 2>&1; then
    deb="$stage/debian"
    mkdir -p "$deb/DEBIAN" "$deb/usr/bin" "$deb/usr/share/applications" \
        "$deb/usr/share/icons/hicolor/256x256/apps" "$deb/usr/share/doc/ars" "$deb/usr/lib/ars"
    install -m755 "${CARGO_TARGET_DIR:-target}/release/ars" "$deb/usr/bin/ars"
    cp -R "$stage/$name/ffmpeg" "$deb/usr/lib/ars/ffmpeg"
    cp -R "$stage/$name/lib" "$deb/usr/lib/ars/lib"
    cp assets/icon.png "$deb/usr/share/icons/hicolor/256x256/apps/ars.png"
    cp -R docs/licenses "$deb/usr/share/doc/ars/"
    cp assets/fonts/allo/OFL.txt "$deb/usr/share/doc/ars/licenses/Allo-OFL.txt"
    cp LICENSE installer/linux/README.md "$deb/usr/share/doc/ars/"
    cat > "$deb/usr/share/applications/ars.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=Ars
Comment=Rename videos, change formats, diagnose, recover, and edit tracks
Exec=ars --files %F
Icon=ars
Terminal=false
Categories=Utility;FileTools;
MimeType=video/x-matroska;video/mp4;video/quicktime;video/x-msvideo;video/webm;video/x-m4v;video/mpeg;video/mp2t;video/ogg;video/x-ms-wmv;video/x-flv;video/3gpp;video/3gpp2;
StartupWMClass=ars
EOF
    cat > "$deb/DEBIAN/control" <<EOF
Package: ars
Version: $version
Architecture: $(dpkg --print-architecture)
Maintainer: yaboirar <yaboirar@users.noreply.github.com>
Section: utils
Priority: optional
Installed-Size: $(du -sk "$deb/usr" | cut -f1)
Depends: libc6 (>= 2.39), libgcc-s1, libxkbcommon0, libxkbcommon-x11-0, libx11-6, libxcb1, libxcursor1, libxi6, libxrandr2, libwayland-client0, libegl1, libgl1
Recommends: xdg-desktop-portal, fonts-dejavu-core, fonts-noto-cjk, fonts-noto-core
Homepage: https://github.com/yaboirar/Ars
Description: Local desktop video file manager
 A video player and eight local tools: batch rename episodes and movies,
 change video formats without re-encoding, compress, trim, join, and crop videos,
 diagnose and fix playback problems, recover damaged videos, and manage
 audio and subtitle tracks.
EOF
    dpkg-deb --root-owner-group --build "$deb" "dist/Ars-${version}-linux-$(dpkg --print-architecture).deb"
fi
