#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
cargo build --release --locked
d=$(mktemp -d)
trap 'rm -rf -- "$d"' EXIT
export HOME=$d XDG_RUNTIME_DIR=$d XDG_CONFIG_HOME=$d XDG_CACHE_HOME=$d XDG_DATA_HOME=$d XDG_STATE_HOME=$d
export GSETTINGS_BACKEND=memory
unset DISPLAY WAYLAND_SOCKET WAYLAND_DISPLAY
display=zero-pair-$$
run_test(){
    dbus-run-session -- mutter --headless --wayland --no-x11 --virtual-monitor 1280x800@60 --wayland-display "$display" -- env WAYLAND_DISPLAY="$display" timeout 60 "$@"
}
run_test bash tests/remote.sh
