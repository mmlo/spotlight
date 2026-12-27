import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import Meta from 'gi://Meta';
import Shell from 'gi://Shell';
import { Extension } from 'resource:///org/gnome/shell/extensions/extension.js';
import * as Main from 'resource:///org/gnome/shell/ui/main.js';

const IFACE_XML = `
<node>
  <interface name="org.spotlight.Windows">
    <method name="List">
      <arg type="s" direction="out" name="windows_json"/>
    </method>
    <method name="Focus">
      <arg type="s" direction="in" name="id"/>
      <arg type="b" direction="out" name="ok"/>
    </method>
    <method name="Close">
      <arg type="s" direction="in" name="id"/>
      <arg type="b" direction="out" name="ok"/>
    </method>
    <method name="Tile">
      <arg type="s" direction="in" name="id"/>
      <arg type="s" direction="in" name="mode"/>
      <arg type="b" direction="out" name="ok"/>
    </method>
  </interface>
</node>`;

export default class SpotlightWindowsExtension extends Extension {
    enable() {
        this._tileTimerId = 0;
        this._cancellable = new Gio.Cancellable();
        this._dbus = Gio.DBusExportedObject.wrapJSObject(IFACE_XML, this);
        this._dbus.export(Gio.DBus.session, '/org/spotlight/Windows');
        this._nameId = Gio.bus_own_name(
            Gio.BusType.SESSION,
            'org.spotlight.Windows',
            Gio.BusNameOwnerFlags.NONE,
            null,
            null,
            null
        );
    }

    disable() {
        if (this._cancellable) {
            this._cancellable.cancel();
            this._cancellable = null;
        }
        if (this._tileTimerId) {
            GLib.Source.remove(this._tileTimerId);
            this._tileTimerId = 0;
        }
        if (this._nameId) {
            Gio.bus_unown_name(this._nameId);
            this._nameId = null;
        }
        if (this._dbus) {
            this._dbus.unexport();
            this._dbus = null;
        }
    }

    _allWindows() {
        let raw = [];
        if (typeof global.display.get_tab_list === 'function') {
            raw = global.display.get_tab_list(Meta.TabList.NORMAL_ALL, null)
                .map(w => (typeof w.is_attached_dialog === 'function' && w.is_attached_dialog()
                    ? w.get_transient_for()
                    : w));
        } else {
            raw = global.get_window_actors().map(a => a.meta_window);
        }
        const seen = new Set();
        const out = [];
        const tracker = Shell.WindowTracker.get_default();
        for (const w of raw) {
            if (!w || w.is_skip_taskbar() || w.get_window_type() !== Meta.WindowType.NORMAL)
                continue;
            const wmClass = w.get_wm_class() || '';
            const app = tracker ? tracker.get_window_app(w) : null;
            const appId = app && typeof app.get_id === 'function' ? (app.get_id() || '') : '';
            if (wmClass === 'Spotlight' || wmClass === 'dev.mmlo.Spotlight'
                || appId === 'dev.mmlo.Spotlight.desktop' || appId === 'spotlight.desktop')
                continue;
            const wid = w.get_id();
            if (seen.has(wid))
                continue;
            seen.add(wid);
            out.push(w);
        }
        return out;
    }

    _findWindow(idStr) {
        if (!idStr) {
            const focused = global.display.focus_window;
            if (focused && focused.get_wm_class() !== 'Spotlight'
                && focused.get_wm_class() !== 'dev.mmlo.Spotlight')
                return focused;
            return this._allWindows()[0] || null;
        }
        return this._allWindows().find(w => String(w.get_id()) === String(idStr)) || null;
    }

    _takesMaximizeFlags(win) {
        return Boolean(Meta.MaximizeFlags)
            && typeof win.set_maximize_flags !== 'function'
            && typeof win.maximize === 'function'
            && win.maximize.length >= 1;
    }

    _unmaximizeWindow(win) {
        if (typeof win.is_fullscreen === 'function' && win.is_fullscreen())
            win.unmake_fullscreen();
        const flags = typeof win.get_maximized === 'function'
            ? win.get_maximized()
            : (typeof win.get_maximize_flags === 'function' ? win.get_maximize_flags() : 0);
        const wasMax = Boolean(flags)
            || Boolean(typeof win.is_maximized === 'function' && win.is_maximized())
            || Boolean(win.maximized_horizontally)
            || Boolean(win.maximized_vertically);
        if (this._takesMaximizeFlags(win)) {
            win.unmaximize(Meta.MaximizeFlags.BOTH);
        } else if (wasMax) {
            win.unmaximize();
        }
        return wasMax;
    }

    _maximizeWindow(win) {
        if (typeof win.is_fullscreen === 'function' && win.is_fullscreen())
            win.unmake_fullscreen();
        if (this._takesMaximizeFlags(win)) {
            win.maximize(Meta.MaximizeFlags.BOTH);
        } else {
            win.maximize();
        }
    }

    _currentTime() {
        if (typeof global.display.get_current_time_roundtrip === 'function')
            return global.display.get_current_time_roundtrip();
        return global.get_current_time();
    }

    _unwrapVariant(v) {
        if (v && typeof v.deep_unpack === 'function')
            return v.deep_unpack();
        return v;
    }

    _withAllowedCaller(invocation, fallbackVariant, onAllowed) {
        const sender = invocation.get_sender();
        if (!sender) {
            this._denyCaller(invocation);
            return;
        }
        Gio.DBus.session.call(
            'org.freedesktop.DBus',
            '/org/freedesktop/DBus',
            'org.freedesktop.DBus',
            'GetConnectionCredentials',
            new GLib.Variant('(s)', [sender]),
            new GLib.VariantType('(a{sv})'),
            Gio.DBusCallFlags.NONE,
            500,
            this._cancellable || null,
            (conn, res) => {
                if (!this._dbus) {
                    this._denyCaller(invocation);
                    return;
                }
                let allowed = false;
                try {
                    const reply = conn.call_finish(res);
                    const [creds] = reply.deep_unpack();
                    const uid = this._unwrapVariant(creds['UnixUserID']);
                    const pid = this._unwrapVariant(creds['ProcessID'] ?? creds['UnixProcessID']);
                    const secLabel = this._unwrapVariant(creds['LinuxSecurityLabel']);

                    if (typeof uid === 'number' && uid === GLib.get_user_id()
                        && typeof pid === 'number' && pid > 1) {
                        let labelStr = '';
                        if (typeof secLabel === 'string') {
                            labelStr = secLabel.trim();
                        } else if (secLabel instanceof Uint8Array) {
                            labelStr = new TextDecoder('utf-8').decode(secLabel).replace(/\0+$/, '').trim();
                        }

                        let sandboxed = labelStr.startsWith('snap.');

                        // World-readable cgroup check (does not require ptrace_may_access).
                        if (!sandboxed) {
                            const [cgOk, cgBytes] = GLib.file_get_contents(`/proc/${pid}/cgroup`);
                            if (!cgOk || !cgBytes) {
                                sandboxed = true;
                            } else {
                                const cgroup = new TextDecoder('utf-8').decode(cgBytes);
                                if (cgroup.includes('app-flatpak-') || cgroup.includes('snap.'))
                                    sandboxed = true;
                            }
                        }

                        // Fail closed if /proc/<pid>/root is inaccessible (e.g. PR_SET_DUMPABLE=0 / Yama EACCES).
                        if (!sandboxed) {
                            if (!GLib.file_test(`/proc/${pid}/root`, GLib.FileTest.IS_DIR)) {
                                sandboxed = true;
                            } else if (GLib.file_test(`/proc/${pid}/root/.flatpak-info`, GLib.FileTest.EXISTS)) {
                                sandboxed = true;
                            }
                        }

                        if (!sandboxed) {
                            try {
                                const [ok, bytes] = GLib.file_get_contents(`/proc/${pid}/attr/current`);
                                if (ok && bytes) {
                                    const attr = new TextDecoder('utf-8').decode(bytes).trim();
                                    if (attr.startsWith('snap.'))
                                        sandboxed = true;
                                }
                            } catch (_e) {
                                // LSM attr file may not exist on all kernels.
                            }
                        }

                        allowed = !sandboxed;
                    }
                } catch (_e) {
                    allowed = false;
                }

                if (!allowed) {
                    this._denyCaller(invocation);
                    return;
                }

                try {
                    onAllowed();
                } catch (_e) {
                    invocation.return_value(fallbackVariant);
                }
            }
        );
    }

    _denyCaller(invocation) {
        invocation.return_error_literal(
            Gio.DBusError,
            Gio.DBusError.ACCESS_DENIED,
            'Sandboxed caller is not permitted to control windows'
        );
    }

    ListAsync(_params, invocation) {
        this._withAllowedCaller(invocation, new GLib.Variant('(s)', ['[]']), () => {
            const tracker = Shell.WindowTracker.get_default();
            const list = this._allWindows().map(w => {
                const app = tracker ? tracker.get_window_app(w) : null;
                return {
                    id: w.get_id(),
                    title: w.get_title() || '',
                    wm_class: w.get_wm_class() || '',
                    app_id: app && typeof app.get_id === 'function' ? (app.get_id() || '') : '',
                    app_name: app && typeof app.get_name === 'function' ? (app.get_name() || '') : '',
                    pid: w.get_pid() || 0,
                    workspace: w.get_workspace() ? w.get_workspace().index() : 0,
                };
            });
            invocation.return_value(new GLib.Variant('(s)', [JSON.stringify(list)]));
        });
    }

    FocusAsync([id], invocation) {
        this._withAllowedCaller(invocation, new GLib.Variant('(b)', [false]), () => {
            if (!id || !String(id).trim()) {
                invocation.return_value(new GLib.Variant('(b)', [false]));
                return;
            }
            const win = this._findWindow(id);
            if (!win) {
                invocation.return_value(new GLib.Variant('(b)', [false]));
                return;
            }
            if (win.minimized)
                win.unminimize();
            Main.activateWindow(win, this._currentTime());
            invocation.return_value(new GLib.Variant('(b)', [true]));
        });
    }

    CloseAsync([id], invocation) {
        this._withAllowedCaller(invocation, new GLib.Variant('(b)', [false]), () => {
            if (!id || !String(id).trim()) {
                invocation.return_value(new GLib.Variant('(b)', [false]));
                return;
            }
            const win = this._findWindow(id);
            if (!win) {
                invocation.return_value(new GLib.Variant('(b)', [false]));
                return;
            }
            win.delete(this._currentTime());
            invocation.return_value(new GLib.Variant('(b)', [true]));
        });
    }

    TileAsync([id, mode], invocation) {
        this._withAllowedCaller(invocation, new GLib.Variant('(b)', [false]), () => {
            const win = this._findWindow(id);
            if (!win) {
                invocation.return_value(new GLib.Variant('(b)', [false]));
                return;
            }
            if (win.minimized)
                win.unminimize();

            if (mode === 'maximize') {
                this._maximizeWindow(win);
                Main.activateWindow(win, this._currentTime());
                invocation.return_value(new GLib.Variant('(b)', [true]));
                return;
            }

            const rect = win.get_work_area_current_monitor();
            let x = rect.x;
            let y = rect.y;
            let w = rect.width;
            let h = rect.height;

            if (mode === 'left') {
                w = Math.floor(rect.width / 2);
            } else if (mode === 'right') {
                const half = Math.floor(rect.width / 2);
                x = rect.x + half;
                w = rect.width - half;
            } else if (mode === 'center') {
                w = Math.floor(rect.width * 0.72);
                h = Math.floor(rect.height * 0.78);
                x = rect.x + Math.floor((rect.width - w) / 2);
                y = rect.y + Math.floor((rect.height - h) / 2);
            } else {
                invocation.return_value(new GLib.Variant('(b)', [false]));
                return;
            }

            const wasMax = this._unmaximizeWindow(win);
            Main.activateWindow(win, this._currentTime());
            win.move_resize_frame(true, x, y, w, h);

            if (wasMax) {
                if (this._tileTimerId) {
                    GLib.Source.remove(this._tileTimerId);
                    this._tileTimerId = 0;
                }
                this._tileTimerId = GLib.timeout_add(GLib.PRIORITY_DEFAULT, 60, () => {
                    this._tileTimerId = 0;
                    if (!win || (typeof win.get_compositor_private === 'function' && !win.get_compositor_private()))
                        return GLib.SOURCE_REMOVE;
                    try {
                        win.move_resize_frame(true, x, y, w, h);
                    } catch (_e) {
                        // Window may have been closed before the settle timer fired.
                    }
                    return GLib.SOURCE_REMOVE;
                });
            }
            invocation.return_value(new GLib.Variant('(b)', [true]));
        });
    }
}
