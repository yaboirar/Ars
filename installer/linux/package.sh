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
mkdir -p "$stage/$name/ffmpeg" dist
# Both downloads bring FFmpeg along, so Ars works the same everywhere.
# The address is the one the app itself uses, so src/media/install.rs is the only place to update.
if [ -z "${ARS_FFMPEG_DIR:-}" ]; then
    case "$(uname -m)" in
        x86_64) kind=linux64 ;;
        aarch64) kind=linuxarm64 ;;
        *) echo "No FFmpeg build for $(uname -m)." >&2; exit 1 ;;
    esac
    url=$(sed -n "s/.*url: \"\(https:[^\"]*-$kind-lgpl-[^\"]*\)\".*/\1/p" src/media/install.rs | head -1)
    [ -n "$url" ] || { echo 'No FFmpeg download found in src/media/install.rs.' >&2; exit 1; }
    archive=${url##*/}
    curl -fsSL --proto '=https' --proto-redir '=https' --retry 3 -o "$stage/$archive" "$url"
    curl -fsSL --proto '=https' --proto-redir '=https' --retry 3 -o "$stage/checksums.sha256" "${url%/*}/checksums.sha256"
    (cd "$stage" && grep " [*]\{0,1\}$archive\$" checksums.sha256 | sha256sum -c -)
    mkdir "$stage/unpacked"
    tar -xJf "$stage/$archive" -C "$stage/unpacked" --strip-components=1
    ARS_FFMPEG_DIR="$stage/ffmpeg"
    mkdir "$ARS_FFMPEG_DIR"
    cp "$stage/unpacked/bin/ffmpeg" "$stage/unpacked/bin/ffprobe" "$stage/unpacked/LICENSE.txt" "$ARS_FFMPEG_DIR/"
fi
install -m755 "$ARS_FFMPEG_DIR/ffmpeg" "$ARS_FFMPEG_DIR/ffprobe" "$stage/$name/ffmpeg/"
install -m644 "$ARS_FFMPEG_DIR/LICENSE.txt" "$stage/$name/ffmpeg/LICENSE.txt"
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
 A video player and seven local tools: batch rename episodes and movies,
 change video formats without re-encoding, compress, trim, and join videos,
 diagnose and fix playback problems, recover damaged videos, and manage
 audio and subtitle tracks.
EOF
    dpkg-deb --root-owner-group --build "$deb" "dist/Ars-${version}-linux-$(dpkg --print-architecture).deb"
fi
