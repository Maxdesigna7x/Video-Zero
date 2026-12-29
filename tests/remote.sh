#!/bin/bash
set -eu
[[ "$WAYLAND_DISPLAY" == zero-pair-* ]]
bash tests/fixtures.sh "$HOME"
target/release/video-zero "$HOME/zero.mp4" &
pid=$!
trap 'kill "$pid" 2>/dev/null || true' EXIT
sleep 1.4
remote(){
    gdbus call --session --dest "org.mpris.MediaPlayer2.VideoZero.instance$pid" --object-path /org/mpris/MediaPlayer2 --method "$@"
}
! grep -E 'libgtk|libadwaita' "/proc/$pid/maps" || exit 1
metadata=$(remote org.freedesktop.DBus.Properties.Get org.mpris.MediaPlayer2.Player Metadata)
[[ "$metadata" != *"xesam:title"* && "$metadata" != *"zero.mp4"* ]]
for state in true false; do
    remote org.freedesktop.DBus.Properties.Set org.mpris.MediaPlayer2 Fullscreen "<$state>"
    sleep .2
    remote org.freedesktop.DBus.Properties.Get org.mpris.MediaPlayer2 Fullscreen |grep "$state"
done
remote org.mpris.MediaPlayer2.Player.Pause
sleep .2
remote org.freedesktop.DBus.Properties.Get org.mpris.MediaPlayer2.Player PlaybackStatus |grep Paused
set_and_check(){
    remote org.freedesktop.DBus.Properties.Set org.mpris.MediaPlayer2.Player "$1" "<$2>"
    sleep .25
    remote org.freedesktop.DBus.Properties.Get org.mpris.MediaPlayer2.Player "$1" | grep -F "$2"
}
set_and_check Volume 0.5
set_and_check Rate 1.25
set_and_check LoopStatus "'Track'"
set_and_check LoopStatus "'None'"
remote org.mpris.MediaPlayer2.Player.Seek 2000000
remote org.mpris.MediaPlayer2.Player.Play
sleep .3
remote org.freedesktop.DBus.Properties.Get org.mpris.MediaPlayer2.Player PlaybackStatus |grep Playing
position=$(remote org.freedesktop.DBus.Properties.Get org.mpris.MediaPlayer2.Player Position)
echo "$position"
[[ $position =~ int64\ ([0-9]+) && ${BASH_REMATCH[1]} -gt 2000000 ]]
remote org.mpris.MediaPlayer2.Quit
wait "$pid"
trap - EXIT

# A fresh process opening a different file should inherit the last level.
cp "$HOME/zero.mp4" "$HOME/next.mp4"
target/release/video-zero "$HOME/next.mp4" &
pid=$!
trap 'kill "$pid" 2>/dev/null || true' EXIT
sleep 1.4
remote org.freedesktop.DBus.Properties.Get org.mpris.MediaPlayer2.Player Volume | grep -F '<0.5>'
remote org.mpris.MediaPlayer2.Quit
wait "$pid"
trap - EXIT
