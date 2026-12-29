#!/bin/bash
# Pack alpha masks at each supported integer Wayland scale, in scale order.
set -euo pipefail
cd "$(dirname "$0")"
for svg in *.svg; do
    size=16
    if [[ "$svg" = media-playback-* ]]; then size=32; fi
    for k in 1 2 3 4; do
        rsvg-convert -w $((size*k)) -h $((size*k)) "$svg" |
            ffmpeg -loglevel error -i pipe:0 -vf format=rgba,alphaextract -pix_fmt gray -f rawvideo pipe:1
    done > "${svg%.svg}.mask"
    [[ $(stat -c%s "${svg%.svg}.mask") = $((size*size*30)) ]]
done
