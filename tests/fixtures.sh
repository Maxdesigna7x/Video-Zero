#!/bin/bash
set -eu
mkdir -p "$1"
ffmpeg -loglevel error -y -f lavfi -i testsrc2=size=1600x900 -frames:v 1 -q:v 2 "$1/zero.jpg"
ffmpeg -loglevel error -y -f lavfi -i testsrc2=size=1280x720:rate=30 -t 12 -an -c:v libx264 -preset ultrafast -pix_fmt yuv420p "$1/zero.mp4"
