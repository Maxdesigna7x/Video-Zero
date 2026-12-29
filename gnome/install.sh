#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")"
uuid=video-zero-above@randy.local
dest="${XDG_DATA_HOME:-$HOME/.local/share}/gnome-shell/extensions/$uuid"
install -Dm644 -t "$dest" extension.js metadata.json
# GNOME discovers new local extensions at login. Preserve all other choices.
gjs -c '
const settings = new imports.gi.Gio.Settings({schema_id: "org.gnome.shell"});
const id = ARGV[0];
const enabled = settings.get_strv("enabled-extensions");
const disabled = settings.get_strv("disabled-extensions");
if (disabled.includes(id))
    settings.set_strv("disabled-extensions", disabled.filter(x => x !== id));
if (!enabled.includes(id))
    settings.set_strv("enabled-extensions", [...enabled, id]);
imports.gi.Gio.Settings.sync();
' "$uuid"
echo "Extensión instalada. Si GNOME aún no la detecta, cierra sesión y vuelve a entrar."
