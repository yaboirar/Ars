#!/bin/sh
# Per-user installation. No administrator access required.
set -eu
prefix=${1:-"$HOME/.local"}
case "$prefix" in /*) ;; *) echo 'Choose an absolute install path.' >&2; exit 2 ;; esac
case "$prefix" in *'"'*|*'`'*|*'$'*|*'\'*|*'%'*|*'
'*) echo 'Unsupported characters in the install path.' >&2; exit 2 ;; esac
source_dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
install -Dm755 "$source_dir/ars" "$prefix/bin/ars"
if [ -d "$source_dir/ffmpeg" ]; then
    install -Dm755 "$source_dir/ffmpeg/ffmpeg" "$prefix/lib/ars/ffmpeg/ffmpeg"
    install -Dm755 "$source_dir/ffmpeg/ffprobe" "$prefix/lib/ars/ffmpeg/ffprobe"
    install -Dm644 "$source_dir/ffmpeg/LICENSE.txt" "$prefix/lib/ars/ffmpeg/LICENSE.txt"
    mkdir -p "$prefix/lib/ars/lib"
    install -m644 "$source_dir"/lib/lib*.so.* "$prefix/lib/ars/lib/"
fi
install -Dm644 "$source_dir/icon.png" "$prefix/share/icons/hicolor/256x256/apps/ars.png"
mkdir -p "$prefix/share/applications"
cat > "$prefix/share/applications/ars.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=Ars
Comment=Rename videos, change formats, diagnose, recover, and edit tracks
Exec="$prefix/bin/ars" --files %F
Icon=$prefix/share/icons/hicolor/256x256/apps/ars.png
Terminal=false
Categories=Utility;FileTools;
MimeType=video/x-matroska;video/mp4;video/quicktime;video/x-msvideo;video/webm;video/x-m4v;video/mpeg;video/mp2t;video/ogg;video/x-ms-wmv;video/x-flv;video/3gpp;video/3gpp2;
StartupWMClass=ars
EOF
if command -v update-desktop-database >/dev/null 2>&1; then
    update-desktop-database "$prefix/share/applications" || true
fi
printf 'Installed Ars in %s\n' "$prefix"
printf 'Open your app menu or run "%s/bin/ars".\n' "$prefix"
printf 'For a custom prefix, add its share folder to XDG_DATA_DIRS for menu discovery.\n'
