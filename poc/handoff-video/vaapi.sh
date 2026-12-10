#!/usr/bin/env bash
# Measures H.264 through VA-API on this machine's GPU, next to today's tiles
# and x264, with the same clips as docs/handoff-video-poc.md. Needs ffmpeg
# with h264_vaapi, a VA-API driver that encodes H.264 (check with `vainfo`
# for VAEntrypointEncSlice or VAEntrypointEncSliceLP) and a font named
# DejaVu Sans Mono. More options go to the harness, see `--help`.
#
#   poc/handoff-video/vaapi.sh [--vaapi-device /dev/dri/renderD129] [...]
set -euo pipefail
cd "$(dirname "$0")"

device=/dev/dri/renderD128
arguments=("$@")
for ((index = 0; index < ${#arguments[@]}; index++)); do
    if [ "${arguments[index]}" = --vaapi-device ]; then
        device=${arguments[index + 1]:-}
    fi
done
command -v ffmpeg >/dev/null || { echo "ffmpeg is missing (apt install ffmpeg)" >&2; exit 1; }
ffmpeg -hide_banner -encoders 2>/dev/null | grep -q h264_vaapi || { echo "this ffmpeg has no h264_vaapi" >&2; exit 1; }
[ -e "$device" ] || { echo "no render device at $device; pass --vaapi-device" >&2; exit 1; }
if command -v vainfo >/dev/null; then
    vainfo --display drm --device "$device" 2>/dev/null | grep -i h264 || echo "vainfo lists no H.264 profile on $device" >&2
fi

# Three-second clips, as the tables in the write-up; a later --seconds wins.
# ffmpeg lists h264_vaapi also where the GPU or its driver cannot encode
# H.264. The harness then writes a "failed" row per case, and exits with an
# error when VA-API gave no result at all, which set -e passes on.
results=vaapi-results.md
rm -f "$results"
if ! cargo plane run --release -- --vaapi --seconds 3 --markdown "$results" "$@"; then
    echo "vaapi.sh: the harness failed or VA-API gave no result on $device; the tables in $results, if any, are not a measurement of this GPU" >&2
    exit 1
fi
echo "tables written to $(pwd)/$results"
