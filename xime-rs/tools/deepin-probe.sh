#!/bin/sh
# deepin-probe.sh - 在 deepin / X11 下用模拟按键分层定位 xime 的问题。
#
# 两层，先服务端再客户端：
#
#   层 1（server）不经过键盘：通过 DBus 新建输入上下文，直接 ProcessKeyEvent
#     注入 nihao + 空格，断言 xime 回 CommitString「你好」。
#     通过 => xime 本体、词库、DBus 前端都正常，问题在客户端。
#
#   层 2（client）用一个 GTK3 探针窗口 + /dev/uinput 造的真实键盘：
#     注入 nihao + 空格，读回 GtkEntry 的最终文本。
#     通过 => fcitx5-gtk 模块被加载、环境变量生效、客户端到 xime 的链路通。
#     失败 => 看 PREEDIT：有预编辑说明连上了但提交没落；完全没有说明
#     模块没加载或 GTK_IM_MODULE 没生效。
#
# 用法:
#   tools/deepin-probe.sh            两层都跑
#   tools/deepin-probe.sh server     只跑服务端
#   tools/deepin-probe.sh client     只跑客户端（会 sudo 打开 /dev/uinput）
#
# 前置:
#   - xime 的 DBus 前端已在跑，且持有 org.fcitx.Fcitx5
#     （xime-compat start 或 xime-both --dbus-only）
#   - 层 1 需要 /usr/bin/python3 带 dbus + gi
#   - 层 2 需要 python3-gi、GTK3、/dev/uinput 可写
set -u

ROOT=$(cd "$(dirname "$0")/../.." && pwd)
TOOLS="$ROOT/xime-rs/tools"
PY=${PYTHON:-/usr/bin/python3}
MODE=${1:-all}

say() { printf '%s\n' "$*"; }
ok() { printf '  [通过] %s\n' "$*"; }
bad() { printf '  [失败] %s\n' "$*"; }
skip() { printf '  [跳过] %s\n' "$*"; }

show_env() {
    say "== 0. 会话与 DBus 服务 =="
    say "  DISPLAY=${DISPLAY:-<空>}  XDG_SESSION_TYPE=${XDG_SESSION_TYPE:-<空>}"
    say "  桌面=${XDG_CURRENT_DESKTOP:-${XDG_SESSION_DESKTOP:-<未知>}}"
    if ! command -v busctl >/dev/null 2>&1; then
        bad "找不到 busctl（systemd 工具）"
        return 1
    fi
    _line=$(busctl --user list 2>/dev/null |
        awk '$1 == "org.fcitx.Fcitx5" && $2 != "-" { print $2 " " $3; exit }')
    if [ -z "$_line" ]; then
        bad "org.fcitx.Fcitx5 无人持有"
        say "         先执行: xime-compat start"
        return 1
    fi
    _pid=${_line%% *}
    _proc=${_line#* }
    say "  org.fcitx.Fcitx5 持有者: ${_proc}（PID ${_pid}）"
    if [ "$_proc" != "xime" ]; then
        bad "持有者不是 xime，客户端会连到 fcitx5"
        say "         先执行: xime-compat start"
        return 1
    fi
    ok "xime 持有 org.fcitx.Fcitx5"
    return 0
}

check_python_dbus() {
    "$PY" -c 'import dbus, dbus.mainloop.glib; from gi.repository import GLib' \
        >/dev/null 2>&1
}

run_server() {
    say
    say "== 1. 服务端：DBus 模拟按键（不经过键盘） =="
    if ! command -v gdbus >/dev/null 2>&1; then
        bad "找不到 gdbus"
        say "         安装: sudo apt install libglib2.0-bin"
        return 1
    fi
    if ! check_python_dbus; then
        bad "$PY 缺 dbus/gi"
        say "         安装: sudo apt install python3-dbus python3-gi"
        return 1
    fi
    if [ ! -x "$TOOLS/verify-real-input.sh" ]; then
        bad "找不到 $TOOLS/verify-real-input.sh"
        return 1
    fi
    # 明确切到中文；xime 的 IM 名是 pinyin，不是 fcitx5 的拼音引擎名。
    gdbus call --session --dest org.fcitx.Fcitx5 --object-path /controller \
        --method org.fcitx.Fcitx.Controller1.SetCurrentIM pinyin \
        >/dev/null 2>&1 || true
    if sh "$TOOLS/verify-real-input.sh" nihao 你好; then
        ok "DBus 端到端组字/上屏正常"
        return 0
    fi
    bad "DBus 端到端失败：问题在 xime 服务端或 DBus 前端"
    say "         可再跑: xime --query nihao（只看词库，不经 DBus）"
    return 1
}

check_client_deps() {
    "$PY" -c 'import gi; gi.require_version("Gtk", "3.0"); from gi.repository import Gtk' \
        >/dev/null 2>&1
}

run_client() {
    say
    say "== 2. 客户端：GTK3 探针 + /dev/uinput 模拟真实键盘 =="
    if [ -z "${DISPLAY:-}" ]; then
        bad "没有 DISPLAY，层 2 需要图形会话"
        return 1
    fi
    if ! check_client_deps; then
        bad "$PY 缺 PyGObject/GTK3"
        say "         安装: sudo apt install python3-gi gir1.2-gtk-3.0"
        return 1
    fi
    if [ ! -r /dev/uinput ] || [ ! -w /dev/uinput ]; then
        bad "/dev/uinput 不可写，uinput 注入需要 root"
        say "         脚本会用 sudo 跑注入那一步"
    fi

    _out=$(mktemp /tmp/xime-gtk3-probe-XXXXXX.txt)
    _log=$(mktemp /tmp/xime-gtk3-probe-XXXXXX.log)
    say "  启动 GTK3 探针（窗口名 xime-probe）…"
    GTK_IM_MODULE=fcitx5 QT_IM_MODULE=fcitx5 \
        "$PY" "$TOOLS/gtk3-probe.py" --seconds 14 --out "$_out" \
        >"$_log" 2>&1 &
    _probe=$!

    _i=0
    while [ "$_i" -lt 30 ]; do
        grep -q '^READY' "$_log" 2>/dev/null && break
        kill -0 "$_probe" 2>/dev/null || break
        _i=$((_i + 1))
        sleep 0.2
    done
    if ! grep -q '^READY' "$_log" 2>/dev/null; then
        bad "GTK3 探针没有起来"
        sed 's/^/         /' "$_log" | tail -10
        kill "$_probe" 2>/dev/null || true
        return 1
    fi
    ok "探针窗口已显示"

    # 尽量把焦点交给探针；没有 wmctrl 就靠用户点一下。
    if command -v wmctrl >/dev/null 2>&1; then
        wmctrl -a xime-probe >/dev/null 2>&1 || true
    fi
    say "  3 秒后注入 nihao + 空格；若窗口没焦点，请点一下输入框"
    sleep 3

    if [ "$(id -u)" -eq 0 ]; then
        "$PY" "$TOOLS/uinput-send.py" text:nihao space || true
    elif command -v sudo >/dev/null 2>&1; then
        sudo "$PY" "$TOOLS/uinput-send.py" text:nihao space || true
    else
        bad "需要 root 打开 /dev/uinput，但找不到 sudo"
        kill "$_probe" 2>/dev/null || true
        return 1
    fi

    wait "$_probe" 2>/dev/null || true
    say "  --- 探针事件（末尾） ---"
    if [ -f "$_out.events" ]; then
        tail -20 "$_out.events" | sed 's/^/    /'
    else
        tail -20 "$_log" | sed 's/^/    /'
    fi
    _text=$(sed -n 's/^text=//p' "$_out" 2>/dev/null | head -1)
    say "  最终文本: ${_text:-<空>}"

    if [ "$_text" = "你好" ]; then
        ok "客户端链路正常：fcitx5-gtk 已连上 xime 并提交「你好」"
        rm -f "$_out" "$_out.events" "$_log"
        return 0
    fi
    if grep -q '^PREEDIT' "$_out.events" 2>/dev/null; then
        bad "有预编辑但没提交「你好」：客户端已连上，问题在提交/上屏"
    else
        bad "没有预编辑：GTK 没有走 fcitx5 模块（GTK_IM_MODULE 或模块缺失）"
        say "         检查: dpkg -l | grep fcitx5-frontend-gtk3"
        say "         检查: GTK_IM_MODULE=fcitx5 是否传给了应用"
    fi
    say "         事件文件: $_out.events（保留供排查）"
    return 1
}

case "$MODE" in
    server) do_server=1; do_client=0 ;;
    client) do_server=0; do_client=1 ;;
    all|"") do_server=1; do_client=1 ;;
    -h|--help)
        sed -n '2,30p' "$0" | sed 's/^# \{0,1\}//'
        exit 0
        ;;
    *) say "未知参数: $MODE" >&2; exit 2 ;;
esac

show_env || exit 1
_rc=0
if [ "$do_server" -eq 1 ]; then
    run_server || _rc=1
fi
if [ "$do_client" -eq 1 ]; then
    run_client || _rc=1
fi

say
if [ "$_rc" -eq 0 ]; then
    say "结论: 通过"
else
    say "结论: 有失败项，按上面的 [失败] 继续查"
fi
exit "$_rc"
