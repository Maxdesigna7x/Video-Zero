import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import Meta from 'gi://Meta';
import {Extension} from 'resource:///org/gnome/shell/extensions/extension.js';

export default class VideoAbove extends Extension {
    enable() {
        const dir = GLib.build_filenamev([GLib.get_user_state_dir(), 'media-zero']);
        GLib.mkdir_with_parents(dir, 0o700);
        this._path = GLib.build_filenamev([dir, 'video-above']);
        this._windows = new Map();
        this._monitor = Gio.File.new_for_path(dir).monitor_directory(Gio.FileMonitorFlags.NONE, null);
        this._monitor.connect('changed', (_, file) => {
            if (file.get_path() === this._path)
                this._reload();
        });
        this._reload();
        this._map = global.window_manager.connect('map', (_, actor) => this._track(actor.meta_window));
        for (const actor of global.get_window_actors())
            this._track(actor.meta_window);
    }

    _reload() {
        const [ok, data] = GLib.file_test(this._path, GLib.FileTest.EXISTS)
            ? GLib.file_get_contents(this._path) : [false, null];
        this._above = ok && data[0] === 49;
        for (const win of this._windows.keys())
            this._apply(win);
    }

    _track(win) {
        if (!win || this._windows.has(win) || win.get_wm_class() !== 'org.zero.Video' ||
            win.get_window_type() !== Meta.WindowType.NORMAL)
            return;
        const fullscreen = win.connect('notify::fullscreen', () => this._apply(win));
        const gone = win.connect('unmanaged', () => {
            win.disconnect(fullscreen);
            this._windows.delete(win);
        });
        this._windows.set(win, [fullscreen, gone]);
        this._apply(win);
    }

    _apply(win) {
        if (win.is_above() === this._above)
            return;
        if (this._above)
            win.make_above();
        else
            win.unmake_above();
    }

    disable() {
        global.window_manager.disconnect(this._map);
        this._monitor.cancel();
        this._monitor = null;
        for (const [win, signals] of this._windows) {
            for (const id of signals)
                win.disconnect(id);
            if (this._above && win.is_above())
                win.unmake_above();
        }
        this._windows.clear();
    }
}
