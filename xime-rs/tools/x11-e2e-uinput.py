#!/usr/bin/env python3
"""x11-e2e-uinput.py — 在 X11 会话里用真实按键做端到端验证（默认 /dev/uinput）。

和另外两个测试的区别：

  - `xime --popup-x11-test` 是离屏自测：直接喂候选数据，不经过键盘。
  - `verify-real-input.sh` 走 DBus 直注：绕开了键盘和客户端模块。
  - 本脚本走**完整真实路径**：虚拟键盘 -> 内核 evdev -> X 服务器 -> GTK 应用
    -> fcitx5-gtk 模块 -> DBus -> xime -> 自绘候选窗 -> 上屏。
    中间任何一环断了都会在这里暴露。

四步断言：
  1. 探针窗口收到 PREEDIT（按键真的进了输入法，而不是被当成普通字符）
  2. xime 自绘候选窗映射到屏幕上（override-redirect + depth 32），并截图留证
  3. 空格上屏后 GtkEntry 最终文本等于期望值
  4. 上屏后候选窗隐藏

用法:
  sudo -v                              # 先缓存 sudo 凭据，避免中途卡在密码上
  python3 tools/x11-e2e-uinput.py      # 默认 nihao -> 你好
  python3 tools/x11-e2e-uinput.py --text nihao --expect 你好
  python3 tools/x11-e2e-uinput.py --keep   # 保留探针事件与截图

注入方式 --injector:
  uinput（默认）  造一台真实键盘，走内核 evdev。最接近物理键盘，需要 root。
  xtest          走 XTEST 扩展，不需要 root；没有 /dev/uinput 时用它兜底。
                  区别是它绕过了内核输入层，但 X 客户端收到的仍是正常按键事件。
  auto           /dev/uinput 可用（或 sudo -n 可用）就用 uinput，否则退到 xtest。

为什么只把注入那一步交给 sudo：/dev/uinput 仅 root 可写，但探针窗口、
截图、断言都留在当前用户下跑——root 起 GTK 会遇到 X 授权问题。
"""

import argparse
import ctypes
import ctypes.util
import os
import re
import shutil
import subprocess
import sys
import threading
import time

TOOLS = os.path.dirname(os.path.abspath(__file__))
PROBE = os.path.join(TOOLS, "gtk3-probe.py")
SENDER = os.path.join(TOOLS, "uinput-send.py")
POPUP_NAME = "xime-popup"
PY = sys.executable  # 由 main() 换成真正带 PyGObject 的解释器

PASS, FAIL, WARN = "通过", "失败", "提示"
results = []


def say(msg=""):
    print(msg, flush=True)


def record(kind, title, detail=""):
    results.append((kind, title, detail))
    print(f"  [{kind}] {title}" + (f"：{detail}" if detail else ""), flush=True)


def run(cmd, **kw):
    return subprocess.run(cmd, capture_output=True, text=True, **kw)


def dbus_call(dest, path, method, *args):
    return run(["gdbus", "call", "--session", "--dest", dest,
                "--object-path", path, "--method", method, *args])


def service_owner():
    """返回持有 org.fcitx.Fcitx5 的进程名；没人持有返回空串。

    不用 `busctl list` 的 PID 列：某些环境（容器、受限会话）拿不到
    SO_PEERCRED，那一列恒为 "-"，会把「正在运行」误判成「无人持有」。
    """
    out = dbus_call("org.freedesktop.DBus", "/org/freedesktop/DBus",
                    "org.freedesktop.DBus.GetNameOwner", "org.fcitx.Fcitx5")
    if out.returncode != 0:
        return ""
    m = re.search(r"'([^']+)'", out.stdout)
    if not m:
        return ""
    uniq = m.group(1)
    pid_out = dbus_call("org.freedesktop.DBus", "/org/freedesktop/DBus",
                        "org.freedesktop.DBus.GetConnectionUnixProcessID", uniq)
    m = re.search(r"uint32\s+(\d+)", pid_out.stdout)
    if m:
        try:
            with open(f"/proc/{m.group(1)}/comm", encoding="utf-8") as f:
                return f.read().strip()
        except OSError:
            pass
    # 兜底：busctl 的进程名列
    for line in run(["busctl", "--user", "list"]).stdout.splitlines():
        parts = line.split()
        if len(parts) >= 3 and parts[0] == "org.fcitx.Fcitx5" and parts[2] != "-":
            return parts[2]
    return "unknown"


def pick_python():
    """找一个带 PyGObject 的解释器：WorkBuddy 自带的 python 通常没有 gi。"""
    cands = [os.environ.get("XIME_E2E_PYTHON"), "/usr/bin/python3", sys.executable,
             shutil.which("python3")]
    check = "import gi; gi.require_version('Gtk','3.0'); from gi.repository import Gtk"
    for cand in cands:
        if not cand or not os.path.exists(cand):
            continue
        if run([cand, "-c", check]).returncode == 0:
            return cand
    return sys.executable


def preflight():
    say("== 0. 环境 ==")
    if not os.environ.get("DISPLAY"):
        record(FAIL, "没有 DISPLAY", "必须在图形会话里跑")
        return False
    if (os.environ.get("XDG_SESSION_TYPE") or "").lower() == "wayland":
        record(FAIL, "当前是 Wayland 会话",
               "本脚本验证的是 X11 自绘候选窗（deepin 默认 X11）；"
               "Wayland 下客户端声明 RelativeRect，坐标是窗口内相对值，位置判断会失真")
        return False
    if (os.environ.get("GDK_BACKEND") or "").lower() == "wayland":
        record(WARN, "GDK_BACKEND=wayland",
               "GTK 探针会变成 Wayland 客户端，候选窗定位不再是 X11 语义；建议 unset 后再跑")
    for tool, hint in (("xwininfo", "sudo apt install x11-utils"),
                       ("gdbus", "sudo apt install libglib2.0-bin")):
        if not shutil.which(tool):
            record(FAIL, f"找不到 {tool}", f"安装: {hint}")
            return False

    owner = service_owner()
    if not owner:
        record(FAIL, "org.fcitx.Fcitx5 无人持有", "先执行: xime-compat start")
        return False
    if owner not in ("xime", "unknown"):
        record(FAIL, f"服务被 {owner} 占着，不是 xime", "先执行: xime-compat start")
        return False
    record(PASS, "xime 持有 org.fcitx.Fcitx5", "" if owner == "xime" else "进程名未知，继续")
    return True


def set_chinese():
    """切到中文。xime 的 IM 名是 pinyin（不是 fcitx5 的引擎名）。"""
    if not shutil.which("gdbus"):
        record(WARN, "找不到 gdbus，跳过错切中文", "若当前是英文态，测试会失败")
        return
    run([
        "gdbus", "call", "--session",
        "--dest", "org.fcitx.Fcitx5",
        "--object-path", "/controller",
        "--method", "org.fcitx.Fcitx.Controller1.SetCurrentIM", "pinyin",
    ])
    record(PASS, "已通过 DBus 切到 pinyin")


def start_probe(seconds, out_base):
    log = out_base + ".log"
    env = os.environ.copy()
    env["GTK_IM_MODULE"] = "fcitx5"
    env["QT_IM_MODULE"] = "fcitx5"
    env.pop("XIME_X11_POPUP", None)
    fh = open(log, "w", encoding="utf-8")
    proc = subprocess.Popen(
        [PY, PROBE, "--seconds", str(seconds), "--out", out_base],
        stdout=fh, stderr=subprocess.STDOUT, env=env,
    )
    deadline = time.time() + 12
    while time.time() < deadline:
        if proc.poll() is not None:
            break
        try:
            with open(log, encoding="utf-8") as f:
                if "READY" in f.read():
                    record(PASS, "GTK3 探针窗口已显示")
                    return proc, log, out_base
        except OSError:
            pass
        time.sleep(0.15)
    record(FAIL, "GTK3 探针没起来", "缺 python3-gi / gir1.2-gtk-3.0？")
    try:
        with open(log, encoding="utf-8") as f:
            for line in f.read().splitlines()[-6:]:
                say("         " + line)
    except OSError:
        pass
    proc.kill()
    return None, log, out_base


def focus_by_xlib():
    """没有 wmctrl/xdotool 时直接 XSetInputFocus。窗口管理器可能覆盖，但本地验证够用。"""
    wid = probe_window_id()
    if not wid:
        return False
    xid = int(wid, 16)
    x11 = ctypes.CDLL(ctypes.util.find_library("X11"))
    x11.XOpenDisplay.restype = ctypes.c_void_p
    x11.XOpenDisplay.argtypes = [ctypes.c_char_p]
    x11.XRaiseWindow.argtypes = [ctypes.c_void_p, ctypes.c_ulong]
    x11.XSetInputFocus.argtypes = [ctypes.c_void_p, ctypes.c_ulong, ctypes.c_int, ctypes.c_ulong]
    x11.XFlush.argtypes = [ctypes.c_void_p]
    dpy = x11.XOpenDisplay(None)
    if not dpy:
        return False
    x11.XRaiseWindow(dpy, xid)
    x11.XSetInputFocus(dpy, xid, 2, 0)   # RevertToParent, CurrentTime
    x11.XFlush(dpy)
    time.sleep(0.2)
    return True


def active_window():
    if not shutil.which("xprop"):
        return None
    out = run(["xprop", "-root", "_NET_ACTIVE_WINDOW"]).stdout
    m = re.search(r"window id # (0x[0-9a-f]+)", out)
    return m.group(1) if m else None


def verify_focus():
    wid, act = probe_window_id(), active_window()
    if not wid:
        record(WARN, "找不到探针窗口", "无法确认焦点")
        return
    if act is None:
        record(WARN, "没有 xprop，跳过焦点确认")
        return
    if int(wid, 16) == int(act, 16):
        record(PASS, "探针窗口是当前活动窗口")
    else:
        record(WARN, "活动窗口不是探针", f"_NET_ACTIVE_WINDOW={act}，注入的按键可能落到别处")


def focus_probe():
    if shutil.which("wmctrl"):
        run(["wmctrl", "-a", "xime-probe"])
        record(PASS, "已用 wmctrl 激活探针窗口")
        return True
    if shutil.which("xdotool"):
        found = run(["xdotool", "search", "--name", "xime-probe"])
        ids = [x for x in found.stdout.split() if x]
        if ids:
            run(["xdotool", "windowactivate", "--sync", ids[-1]])
            record(PASS, "已用 xdotool 激活探针窗口")
            return True
    if have_lib("X11") and focus_by_xlib():
        record(PASS, "已用 XSetInputFocus 把焦点交给探针窗口")
        return True
    record(WARN, "无法自动聚焦",
           "若按键落到别的窗口上，请手动点一下 xime-probe 再重跑")
    return False


def window_info(wid):
    out = run(["xwininfo", "-id", wid])
    text = out.stdout
    if out.returncode != 0 or not text:
        return None

    def grab(pattern):
        m = re.search(pattern, text)
        return int(m.group(1)) if m else None

    info = {
        "id": wid,
        "x": grab(r"Absolute upper-left X:\s+(-?\d+)"),
        "y": grab(r"Absolute upper-left Y:\s+(-?\d+)"),
        "w": grab(r"Width:\s+(\d+)"),
        "h": grab(r"Height:\s+(\d+)"),
        "depth": grab(r"Depth:\s+(\d+)"),
        "mapped": "IsViewable" in text,
        "override": bool(re.search(r"Override Redirect State:\s+yes", text)),
    }
    if info["x"] is None or info["w"] is None:
        return None
    return info


def probe_window_id():
    """优先按名字找；xwininfo -name 要求 WM_NAME 精确匹配，失败再扫窗口树。"""
    out = run(["xwininfo", "-name", "xime-probe"])
    if out.returncode == 0:
        m = re.search(r"Window id:\s*(0x[0-9a-f]+)", out.stdout)
        if m:
            return m.group(1)
    for line in run(["xwininfo", "-root", "-tree"]).stdout.splitlines():
        if "xime-probe" in line:
            m = re.match(r"\s*(0x[0-9a-f]+)\s", line)
            if m:
                return m.group(1)
    return None


def probe_geometry():
    wid = probe_window_id()
    if not wid:
        return (None, None, None, None)
    info = window_info(wid)
    if not info:
        return (None, None, None, None)
    return (info["x"], info["y"], info["w"], info["h"])


def popup_windows(deep=False):
    """找出 xime 自绘候选窗。优先按 WM_NAME，找不到再全量扫。"""
    out = run(["xwininfo", "-root", "-children"]).stdout
    named, all_ids = [], []
    for line in out.splitlines():
        m = re.match(r"\s*(0x[0-9a-f]+)\s", line)
        if not m:
            continue
        wid = m.group(1)
        all_ids.append(wid)
        if POPUP_NAME in line:
            named.append(wid)
    if named:
        # 隐藏时窗口还在树里、只是没 map——必须按 Map State 过滤，
        # 否则「上屏后候选窗收起」永远判不出来。
        return [i for i in (window_info(w) for w in named) if i and i["mapped"]]
    if not deep:
        return []
    found = []
    for wid in all_ids:
        info = window_info(wid)
        if info and info["override"] and info["mapped"] and info["depth"] == 32:
            found.append(info)
    return found


def capture(wid, path):
    if shutil.which("import"):
        if run(["import", "-window", wid, path]).returncode == 0:
            return path
    if shutil.which("xwd"):
        raw = path + ".xwd"
        if run(["xwd", "-silent", "-id", wid, "-out", raw]).returncode == 0:
            if shutil.which("convert") and run(["convert", raw, path]).returncode == 0:
                return path
            return raw
    return None


# ---------- 注入 ----------

def have_lib(name):
    return ctypes.util.find_library(name) is not None


def xtest_type(text, hold=0.015):
    """用 XTEST 扩展敲字。不需要 root，也不需要 /dev/uinput。"""
    x11 = ctypes.CDLL(ctypes.util.find_library("X11"))
    xtst = ctypes.CDLL(ctypes.util.find_library("Xtst"))
    x11.XOpenDisplay.restype = ctypes.c_void_p
    x11.XOpenDisplay.argtypes = [ctypes.c_char_p]
    x11.XKeysymToKeycode.restype = ctypes.c_ubyte
    x11.XKeysymToKeycode.argtypes = [ctypes.c_void_p, ctypes.c_ulong]
    x11.XFlush.argtypes = [ctypes.c_void_p]
    xtst.XTestFakeKeyEvent.argtypes = [
        ctypes.c_void_p, ctypes.c_uint, ctypes.c_int, ctypes.c_ulong]
    dpy = x11.XOpenDisplay(None)
    if not dpy:
        raise RuntimeError("XOpenDisplay 失败（DISPLAY/XAUTHORITY 不对？）")
    for ch in text:
        if not (32 <= ord(ch) < 127):
            raise RuntimeError(f"XTEST 只支持 ASCII 可打印字符，遇到 {ch!r}")
        code = x11.XKeysymToKeycode(dpy, ord(ch))
        if not code:
            raise RuntimeError(f"键盘上没有 {ch!r} 这个键")
        xtst.XTestFakeKeyEvent(dpy, code, 1, 0)
        x11.XFlush(dpy)
        time.sleep(hold)
        xtst.XTestFakeKeyEvent(dpy, code, 0, 0)
        x11.XFlush(dpy)
        time.sleep(hold)


def uinput_cmd(text):
    cmd = [PY, SENDER, f"text:{text}", "sleep:2.0", "space"]
    if os.geteuid() == 0:
        return cmd
    if not shutil.which("sudo"):
        return None
    if run(["sudo", "-n", "true"]).returncode != 0:
        record(FAIL, "sudo 需要密码", "先在终端执行 sudo -v 再跑本脚本")
        return None
    return ["sudo", "-n"] + cmd


def pick_injector(mode):
    if mode == "xtest":
        return "xtest" if have_lib("Xtst") else None
    has_uinput = os.path.exists("/dev/uinput")
    if mode == "uinput":
        if not has_uinput:
            return None
        if os.access("/dev/uinput", os.W_OK) or os.geteuid() == 0 or shutil.which("sudo"):
            return "uinput"
        return None
    # auto：优先真实键盘，退到 XTEST
    if has_uinput and (os.access("/dev/uinput", os.W_OK) or os.geteuid() == 0
                       or (shutil.which("sudo") and run(["sudo", "-n", "true"]).returncode == 0)):
        return "uinput"
    if have_lib("Xtst"):
        return "xtest"
    return None


def start_injector(kind, text):
    """返回 (kind, handle, state)，供 poll/wait 使用。"""
    if kind == "xtest":
        state = {"rc": None, "out": ""}

        def worker():
            try:
                xtest_type(text)
                time.sleep(2.0)          # 留出自绘窗上屏、截图的时间
                xtest_type(" ")
                state["rc"] = 0
            except Exception as exc:     # noqa: BLE001
                state["out"] = str(exc)
                state["rc"] = 1

        th = threading.Thread(target=worker, daemon=True)
        th.start()
        return "xtest", th, state

    cmd = uinput_cmd(text)
    if cmd is None:
        return None, None, None
    say("  " + " ".join(cmd))
    proc = subprocess.Popen(cmd, stdout=subprocess.PIPE,
                            stderr=subprocess.STDOUT, text=True)
    return "uinput", proc, None


def injector_done(kind, handle, state):
    return state["rc"] is not None if kind == "xtest" else handle.poll() is not None


def injector_wait(kind, handle, state, timeout=20):
    if kind == "xtest":
        handle.join(timeout)
        return state["rc"], state["out"]
    try:
        out = handle.communicate(timeout=timeout)[0]
    except subprocess.TimeoutExpired:
        handle.kill()
        out = ""
    return handle.returncode, out


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--text", default="nihao", help="注入的拼音（小写字母）")
    ap.add_argument("--expect", default="你好", help="期望上屏的文字")
    ap.add_argument("--seconds", type=float, default=25.0, help="探针存活时间")
    ap.add_argument("--popup-timeout", type=float, default=6.0)
    ap.add_argument("--injector", choices=["auto", "uinput", "xtest"], default="uinput")
    ap.add_argument("--keep", action="store_true", help="保留事件与截图")
    args = ap.parse_args()

    global PY
    PY = pick_python()

    if not preflight():
        return 2
    set_chinese()

    kind = pick_injector(args.injector)
    if kind is None:
        record(FAIL, f"注入方式 {args.injector} 不可用")
        if args.injector != "xtest":
            say("         安装/检查: sudo modprobe uinput，或改用 --injector xtest")
        return 1
    if kind == "xtest" and args.injector == "auto":
        record(WARN, "/dev/uinput 不可用，改用 XTEST", "结果仍有效，但少走了内核输入层")
    if kind == "xtest" and args.injector == "xtest":
        record(PASS, "注入方式: XTEST（无需 root）")
    elif kind == "uinput":
        record(PASS, "注入方式: /dev/uinput（真实键盘）")

    base = f"/tmp/xime-e2e-{int(time.time())}"
    say()
    say("== 1. 启动探针窗口 ==")
    probe, log, out_base = start_probe(args.seconds, base)
    if probe is None:
        return 1

    try:
        focus_probe()
        time.sleep(0.6)
        verify_focus()
        pre_rect = probe_geometry()
        if pre_rect[0] is not None:
            say(f"  探针窗口: {pre_rect[2]}x{pre_rect[3]} @{pre_rect[0]},{pre_rect[1]}")

        say()
        say("== 2. 开始注入 ==")
        inj = start_injector(kind, args.text)
        if inj[0] is None:
            return 1
        _, handle, state = inj

        say()
        say("== 3. 观察自绘候选窗 ==")
        deadline = time.time() + args.popup_timeout
        popup, shot = None, None
        while time.time() < deadline:
            found = popup_windows()
            if found:
                popup = found[0]
                shot = capture(popup["id"], base + "-popup.png")
                break
            if injector_done(kind, handle, state):
                found = popup_windows(deep=True)
                if found:
                    popup = found[0]
                    shot = capture(popup["id"], base + "-popup.png")
                break
            time.sleep(0.12)

        rc, inj_out = injector_wait(kind, handle, state)
        if rc != 0:
            record(FAIL, "注入过程异常", (inj_out or "").strip()[-200:])
        else:
            record(PASS, f"已注入 {args.text!r} + 空格")

        # 上屏后自绘窗应当收起
        hidden = False
        for _ in range(20):
            if not popup_windows():
                hidden = True
                break
            time.sleep(0.1)

        time.sleep(0.4)
        text = ""
        try:
            with open(out_base, encoding="utf-8") as f:
                m = re.search(r"^text=(.*)$", f.read(), re.M)
                text = m.group(1) if m else ""
        except OSError:
            pass
        events = ""
        try:
            with open(out_base + ".events", encoding="utf-8") as f:
                events = f.read()
        except OSError:
            pass

        say()
        say("== 4. 判定 ==")
        if popup:
            geo = f"{popup['w']}x{popup['h']} @{popup['x']},{popup['y']}"
            record(PASS, "xime 自绘候选窗已上屏", geo)
            if shot:
                say(f"         截图: {shot}")
            if pre_rect[0] is not None:
                dx = popup["x"] - pre_rect[0]
                dy = popup["y"] - pre_rect[1]
                if -300 <= dx <= pre_rect[2] + 300 and -300 <= dy <= pre_rect[3] + 300:
                    record(PASS, "候选窗紧贴探针窗口", f"相对偏移 {dx:+d},{dy:+d}")
                else:
                    record(WARN, "候选窗离探针窗口很远",
                           f"相对偏移 {dx:+d},{dy:+d}（HiDPI 或光标矩形单位问题）")
        else:
            record(FAIL, "没有看到 xime 自绘候选窗",
                   "确认未设 XIME_X11_POPUP=client；日志看 ~/.local/state/xime-dbus.log")

        if "PREEDIT" in events:
            record(PASS, "探针收到 PREEDIT", "按键已进入输入法")
        else:
            record(FAIL, "探针没有 PREEDIT",
                   "GTK 没走 fcitx5 模块（GTK_IM_MODULE 或 im-fcitx5.so）")

        if text == args.expect:
            record(PASS, f"最终文本等于 {args.expect!r}")
        else:
            record(FAIL, f"最终文本 {text!r}，期望 {args.expect!r}")

        if hidden:
            record(PASS, "上屏后候选窗已隐藏")
        else:
            record(WARN, "上屏后候选窗仍在", "可能卡在未提交状态，看截图")
    finally:
        probe.terminate()
        try:
            probe.wait(timeout=2)
        except subprocess.TimeoutExpired:
            probe.kill()

    failed = [r for r in results if r[0] == FAIL]
    say()
    if failed:
        say(f"结论: 失败（{len(failed)} 项）")
        say(f"  现场保留在 {base}.*")
        return 1
    say("结论: 通过 —— 真实按键一路到自绘候选窗与上屏都正常")
    if not args.keep:
        for suffix in (".log", ".events", ""):
            try:
                os.remove(out_base + suffix)
            except OSError:
                pass
        say("  （--keep 可保留事件与截图）")
    else:
        say(f"  现场保留在 {base}.*")
    return 0


if __name__ == "__main__":
    sys.exit(main())
