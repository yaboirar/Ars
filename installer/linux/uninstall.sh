#!/bin/sh
# Remove only installed app files. Video files are never touched.
set -eu
prefix=${1:-"$HOME/.local"}
case "$prefix" in /*) ;; *) echo 'Choose an absolute install path.' >&2; exit 2 ;; esac
rm -f -- "$prefix/bin/ars" "$prefix/share/applications/ars.desktop" \
    "$prefix/share/icons/hicolor/256x256/apps/ars.png" \
    "$prefix/lib/ars/ffmpeg/ffmpeg" "$prefix/lib/ars/ffmpeg/ffprobe" "$prefix/lib/ars/ffmpeg/LICENSE.txt"
for library in avcodec.so.63 avdevice.so.63 avfilter.so.12 avformat.so.63 avutil.so.61 \
    swresample.so.7 swscale.so.10; do
    rm -f -- "$prefix/lib/ars/lib/lib$library"
done
rmdir "$prefix/lib/ars/ffmpeg" "$prefix/lib/ars/lib" "$prefix/lib/ars" 2>/dev/null || true
if command -v update-desktop-database >/dev/null 2>&1; then
    update-desktop-database "$prefix/share/applications" || true
fi
printf 'Removed Ars from %s.\n' "$prefix"
printf 'Settings and undo history are kept in ${XDG_DATA_HOME:-$HOME/.local/share}/ars.\n'
