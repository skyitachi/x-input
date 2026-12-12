// Xime Focus Bridge（GNOME Shell 扩展）—— 把焦点应用推给 xime。
//
// 为什么必须有它：GNOME 的 org.gnome.Shell.Introspect.GetWindows 其实返回
// 我们需要的全部字段（wm-class / app-id / has-focus），但 GNOME 团队给它加了
// D-Bus 发送方白名单，只放行 XDG desktop portal 与合成器自身，普通进程调用
// 一律 AccessDenied。这是刻意的安全设计，不是遗漏。
//
// 唯一可行的路就是跑在 shell 进程里的扩展：它能直接读 global.display 的焦点
// 窗口，再通过会话总线推给 xime。不读窗口内容、不碰输入、不修改任何设置。

import GLib from 'gi://GLib';
import Gio from 'gi://Gio';

import {Extension} from 'resource:///org/gnome/shell/extensions/extension.js';

const BUS = 'org.xime.Focus';
const PATH = '/Focus';
const IFACE = 'org.xime.Focus';

function push(cls) {
    Gio.DBus.session.call(
        BUS,
        PATH,
        IFACE,
        'SetActiveApp',
        new GLib.Variant('(s)', [cls || '']),
        null,
        Gio.DBusCallFlags.NONE,
        -1,
        null,
        (conn, res) => {
            // xime 没在跑时会 NameHasNoOwner，这是正常情况，静默丢弃
            try {
                conn.call_finish(res);
            } catch (e) {
            }
        }
    );
}

function pushFocused() {
    const win = global.display.focus_window;
    if (!win) {
        // 没有焦点窗口：明确告诉 xime 清缓存，别拿上一个应用的名字套新上下文
        push('');
        return;
    }
    // get_wm_class() 在部分 Wayland 原生应用上为空，此时退回 GTK 应用 ID
    // （形如 org.gnome.Nautilus，xime 侧会归一化成 nautilus）
    const cls = win.get_wm_class() || win.get_gtk_application_id() || '';
    push(cls);
}

export default class XimeFocusExtension extends Extension {
    enable() {
        this._handler = global.display.connect('notify::focus-window', pushFocused);
        pushFocused();
    }

    disable() {
        if (this._handler) {
            global.display.disconnect(this._handler);
            this._handler = 0;
        }
    }
}
