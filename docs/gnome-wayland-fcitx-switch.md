# GNOME Wayland 下在 xime 与 fcitx5 之间切换

本文说明在 GNOME Wayland 会话里，如何在 **xime（IBus 前端）** 与 **fcitx5** 之间
安全、可逆地切换。适用于 xime 0.11.0 及以上版本。

> 安装与首次启用步骤见 [`ubuntu-xime-guide.md`](ubuntu-xime-guide.md)；本文只聚焦
> 「已经装过 fcitx5 / xime 后，两者如何互切、冲突如何排查」。

## 0. 先理解为什么两者不能同时跑

GNOME/Mutter 不实现 `zwp_input_method_v2`，所以 xime 在 GNOME 下走内置 IBus 前端
（`xime --ibus`，由 `ibus-daemon` 按需拉起）。而 fcitx5 的 `ibusfrontend` 插件也会
注册并抢占 `org.freedesktop.IBus`、`org.freedesktop.IBus.Panel`、
`org.freedesktop.portal.IBus`。

同时运行的结果：

- fcitx5 抢走 `org.freedesktop.IBus` 后，systemd 托管的
  `org.freedesktop.IBus.session.GNOME.service`（`Type=dbus BusName=org.freedesktop.IBus`）
  会因总线名丢失而退出；
- `ibus-daemon` 和它拉起的 `xime --ibus` 一起消失，表现为 `ibus list-engine` 只告警、
  `ibus engine` 显示 `No engine is set.`；
- fcitx5 还会把 `~/.config/ibus/bus/` 下的地址文件改写成带
  `fcitx_random_string=...`、`IBUS_DAEMON_PID=<fcitx5 pid>` 的伪造文件，导致后续
  xime / ibus 命令误读。

所以在 GNOME Wayland 下，切换 Input Method 本质上是**在两个互斥的
`org.freedesktop.IBus` 持有者之间交接**：

| 当前状态 | `org.freedesktop.IBus` 持有者 | `org.fcitx.Fcitx5` 持有者 | 典型进程 / 服务 |
|---|---|---|---|
| xime（IBus 前端） | `ibus-daemon` | 无人 | `ibus-daemon` + `xime --ibus` |
| fcitx5 | `fcitx5` | `fcitx5` | `fcitx5` |
| 冲突 / 半切换 | `fcitx5`（但想用 xime）或无人 | 视情况 | IBus 单元失败、`No engine is set.` |

## 1. 先看当前状态

```sh
xime-switch                    # 不带参数：按当前持有者取反（xime ⇄ fcitx5）
xime-setup --status            # 完整诊断：会话、持有者、IBus 单元、im-config、输入源
busctl --user list | grep -E 'org\.freedesktop\.IBus|org\.fcitx\.Fcitx5'
systemctl --user status org.freedesktop.IBus.session.GNOME.service --no-pager
gsettings get org.gnome.desktop.input-sources sources
```

`xime-setup --status` 在 GNOME 下会额外打印：

- `org.freedesktop.IBus` 的持有者（`ibus-daemon` / `fcitx5` / 无人）；
- `org.freedesktop.IBus.session.GNOME.service` 是否 active；
- `im-config` 当前模式；
- `~/.config/ibus/bus/` 是否残留 `fcitx_random_string`；
- GNOME 输入源 `sources` 是否包含 `('ibus', 'xime')`。

## 2. 一键切换（推荐）

### 2.1 命令行

```sh
xime-switch xime       # 切到 xime：停 fcitx5 → 清理残留 → 重启 IBus → 确认 xime
xime-switch fcitx5     # 切到 fcitx5：停 xime → 停 IBus → 启动并确认 fcitx5
```

`xime-switch xime` 在 GNOME 下执行的动作：

1. 停止并 disable fcitx5 的 systemd 用户单元（`omarchy-fcitx5.service` /
   `fcitx5.service`，如存在；避免 `Restart=always` 把它拉回来），必要时强制结束
   残留 `fcitx5` 进程；
2. 若 `~/.config/autostart/org.fcitx.Fcitx5.desktop` 存在，重命名为
   `.xime-disabled`，避免下次登录又被 fcitx5 自启抢回；
3. 若 `im-config` 当前模式含 fcitx，执行 `im-config -w ibus`（旧版为 `-n ibus`），
   并写标记 `~/.local/state/xime/xime-gnome-im-config-switched` 以便切回时恢复；
4. 清理 `~/.config/ibus/bus/` 下空文件、含 `fcitx_random_string` 的伪造文件、以及
   `IBUS_DAEMON_PID` 已死的残留地址文件；
5. 确保 GNOME 输入源 `sources` 含 `('ibus', 'xime')`，并把 `mru-sources` 中的
   xime 放到第一项；
6. 重启 `org.freedesktop.IBus.session.GNOME.service`（无 systemd 时回退
   `ibus-daemon -drx --panel=disable`）；若 `ibus list-engine` 找不到 xime，则
   `ibus write-cache` 后再次重启；
7. 等待 `org.freedesktop.IBus` 回到 `ibus-daemon`，并等待 GNOME 自动激活 xime
   引擎（通常无需手工 `ibus engine xime`）；
8. 提示用 `Super+Space` 切中英，以及当前环境若仍带 `GTK_IM_MODULE/QT_IM_MODULE=fcitx`
   建议重新登录一次以获得干净环境。

`xime-switch fcitx5` 在 GNOME 下执行的动作：

1. 检查 fcitx5 是否已安装（否则提示并保持 IBus 现状）；
2. 停 `xime.service` 并终止残留的 `xime` / `xime-both` 进程，等待退出；
3. 删除 `~/.local/share/dbus-1/services/org.fcitx.Fcitx5.service`（如果存在）：
   否则 D-Bus 激活会把 xime 重新拉回来，`fcitx5 -d` 也会因
   `Unable to request dbus name` 抢不到 `org.fcitx.Fcitx5`；
4. 停止 `org.freedesktop.IBus.session.GNOME.service`，清理残留的 `ibus-daemon` /
   `xime` 进程；
5. 恢复被改名的 fcitx5 自启项（`.xime-disabled` → 原名）；
6. 若之前由 `xime-switch` 改过 `im-config`，恢复为 `fcitx5`；
7. 启动 fcitx5（优先 systemd 用户单元，其次 `systemd-run` 瞬态服务，最后
   `fcitx5 -d`），并确认 `org.fcitx.Fcitx5` 与 `org.freedesktop.IBus` 都由 fcitx5 持有；
8. 提示用 `Ctrl+Space` 切换中英。

> 脚本会处理 KDE / wlroots / GNOME 的差异。在 GNOME 下它通过
> `XDG_CURRENT_DESKTOP`、systemd 用户环境、或 `gnome-shell` 进程自动识别会话；
> 从 SSH 等缺少环境变量的地方执行时，会先从 `systemctl --user show-environment`
> 补齐 `WAYLAND_DISPLAY`、`DISPLAY`、`XAUTHORITY` 等变量。

### 2.2 图形界面

**xime 设置页**：打开 `xime 设置`（`xime --settings`），第一个分组
「输入法切换」会显示当前输入法（GNOME 下按 `org.freedesktop.IBus` 持有者与当前
IBus 引擎判断）以及系统是否安装了 fcitx5，提供两个按钮：

- `切换到 xime` → 执行 `xime-switch xime`
- `切回 fcitx5` → 执行 `xime-switch fcitx5`

**桌面右键动作**：应用入口 `xime-settings.desktop` 带有 `SwitchXime` /
`SwitchFcitx5` 两个 Actions，在支持桌面动作的启动器/桌面里右键 `xime 设置`
可以直接看到「切换到 xime / 切换到 fcitx5」。

**GNOME 顶栏 `zh` 下拉菜单**：xime 的 IBus 引擎通过
`ximEnginePropertyList` 暴露两个操作项：

- `xime 设置…`：打开设置窗口；
- `切换到 fcitx5`：仅当系统检测到 `/usr/bin/fcitx5`（或 `/usr/local/bin/fcitx5`）
  时出现；点击后以独立 cgroup（优先 `systemd-run`）执行 `xime-switch fcitx5`，
  避免切换脚本因为同 cgroup 下的 xime / IBus 被停而一起被杀。

> 切到 fcitx5 后，顶栏的输入法菜单由 fcitx5 接管；要切回 xime 请用
> `xime-switch xime`、`xime 设置` 的「切换到 xime」或桌面右键动作。

### 2.3 安装 / 卸载时的自动行为

- **首次安装**：`postinst` 以目标桌面用户执行 `xime-setup --auto --first-install`。
  它先记录原输入法快照到 `~/.local/state/xime/prev-im.env`，在可连通的图形会话中
  自动切换并接管输入法；无头 SSH / 容器 / 沙箱环境会跳过热切换。
- **升级**：`--upgrade` 只做无感刷新，如果用户此前已主动切到 fcitx5，不会被升级
  抢回 xime。
- **卸载**：`prerm` 在删除文件前执行 `xime-setup --restore-prev`，按快照还原原输入
  法与相关配置；卸载不会卸载 fcitx5 本身。需要手工还原也可执行
  `xime-setup --restore-prev`。

## 3. 手工切换步骤（脚本不可用或排错时）

### 3.1 从 fcitx5 切回 xime

```sh
# 1) 停掉 fcitx5（systemd 单元优先，避免 Restart=always 拉回）
systemctl --user disable --now omarchy-fcitx5.service 2>/dev/null || true
systemctl --user disable --now fcitx5.service 2>/dev/null || true
pkill -x fcitx5 2>/dev/null || true

# 2) 停用 fcitx5 自启项
[ -f ~/.config/autostart/org.fcitx.Fcitx5.desktop ] && \
  mv ~/.config/autostart/org.fcitx.Fcitx5.desktop \
     ~/.config/autostart/org.fcitx.Fcitx5.desktop.xime-disabled

# 3) im-config：新版 Ubuntu 26.10 用 -r/-w，旧版用 -m/-n
im-config -r 2>/dev/null | grep -qi fcitx && im-config -w ibus

# 4) 清理残留的 IBus 地址文件（空/伪造/死 PID）
for f in ~/.config/ibus/bus/*; do
  [ -f "$f" ] || continue
  if [ ! -s "$f" ] || grep -q fcitx_random_string "$f"; then rm -f "$f"; fi
done

# 5) 确保 GNOME 输入源包含 xime（sources 是完整列表，已有其它输入源要一并保留）
gsettings set org.gnome.desktop.input-sources sources \
  "[('xkb', 'us'), ('ibus', 'xime')]"
gsettings set org.gnome.desktop.input-sources mru-sources \
  "[('ibus', 'xime'), ('xkb', 'us')]"

# 6) 重启 IBus 并确认
systemctl --user restart org.freedesktop.IBus.session.GNOME.service
sleep 2
ibus list-engine | grep -i xime
```

若 `ibus list-engine` 仍找不到 xime，再执行：

```sh
ibus write-cache && ibus restart
sleep 2
ibus list-engine | grep -i xime
```

> `ibus-daemon` 手动启动必须带 `-d`（`ibus-daemon -drx --panel=disable`），
> 否则父 shell 退出时会因 `PR_SET_PDEATHSIG` 静默退出，留下死 PID 地址文件。

### 3.2 从 xime 切到 fcitx5

```sh
# 1) 停 xime 并释放 org.fcitx.Fcitx5
systemctl --user disable --now xime.service 2>/dev/null || true
pkill -x xime 2>/dev/null || true
pkill -x xime-both 2>/dev/null || true
rm -f ~/.local/share/dbus-1/services/org.fcitx.Fcitx5.service

# 2) 停 IBus 与残留进程
systemctl --user stop org.freedesktop.IBus.session.GNOME.service 2>/dev/null || true
pkill -x ibus-daemon 2>/dev/null || true

# 3) 恢复 fcitx5 自启项与 im-config（如果之前被 xime-switch 改过）
[ -f ~/.config/autostart/org.fcitx.Fcitx5.desktop.xime-disabled ] && \
  mv ~/.config/autostart/org.fcitx.Fcitx5.desktop.xime-disabled \
     ~/.config/autostart/org.fcitx.Fcitx5.desktop
[ -f ~/.local/state/xime/xime-gnome-im-config-switched ] && im-config -w fcitx5

# 4) 启动 fcitx5
fcitx5 -d
sleep 2

# 5) 确认两个服务名都由 fcitx5 持有
busctl --user list | grep -E 'org\.fcitx\.Fcitx5|org\.freedesktop\.IBus'
```

期望看到 `org.fcitx.Fcitx5` 与 `org.freedesktop.IBus` 的持有者都是 `fcitx5`；
之后用 `Ctrl+Space` 切换 fcitx5 中英。

## 4. 切换后的验证清单

### 切到 xime 后

```sh
xime-setup --status
busctl --user list | grep -E 'org\.freedesktop\.IBus|org\.fcitx\.Fcitx5'
ibus engine                    # 切到中文后应为 xime；英文为 xkb:us::eng
ps -eo pid,cmd | grep -E '[x]ime|[i]bus-daemon'
```

期望：

- `org.freedesktop.IBus` 持有者为 `ibus-daemon`；
- `org.fcitx.Fcitx5` 无人持有（或 fcitx5 未运行）；
- `ibus engine` 为 `xime`（或中输入源后切到 xime）；
- 存在 `xime --ibus` 与 `ibus-daemon` 进程；
- GNOME 输入源列表里有 `('ibus', 'xime')`。

### 切到 fcitx5 后

```sh
busctl --user list | grep -E 'org\.fcitx\.Fcitx5|org\.freedesktop\.IBus'
pgrep -a -x fcitx5
pgrep -a -x xime || echo 'no xime process'
```

期望：

- `org.fcitx.Fcitx5` 与 `org.freedesktop.IBus` 的持有者都是 `fcitx5`；
- 没有 `xime` / `xime --ibus` 残留进程；
- `xime.service` 已停止并取消自启；
- 用户级 D-Bus 服务文件
  `~/.local/share/dbus-1/services/org.fcitx.Fcitx5.service` 不存在（避免把 xime
  拉起）。

## 5. 常见问题与排错

| 现象 | 原因 | 处理 |
|---|---|---|
| `ibus engine` 显示 `No engine is set.`，或 `ibus` 报 `IBUS_CRITICAL ... IBUS_IS_BUS` | fcitx5 抢占了 `org.freedesktop.IBus`，或地址文件损坏 | 执行 `xime-switch xime`；再不行看 `xime-setup --status` |
| 点「切换到 xime」没反应 / `xime --ibus` 卡约 15 秒 | `~/.config/ibus/bus/*` 里有 `fcitx_random_string` 或死 PID 残留（0.11.0 前旧版会误读 `*-unix-0`） | `xime-switch xime` 会自动清理；或手动删掉对应地址文件后重启 IBus |
| `ibus list-engine` 里没有 xime | ibus-daemon 缓存了旧的组件列表，或 `xime.xml` 未安装 | 确认 `/usr/share/ibus/component/xime.xml` 存在；`ibus write-cache && ibus restart` |
| `fcitx5 -d` 报 `Unable to request dbus name` | xime 的用户级 D-Bus 服务文件还在，或 xime 进程未退干净 | 停 `xime.service` / 杀掉 xime，删除 `~/.local/share/dbus-1/services/org.fcitx.Fcitx5.service` 后再启动 fcitx5 |
| `xime-setup --status` 提示 im-config 含 fcitx | `im-config` 仍指向 fcitx5 | `xime-switch xime` 会切到 ibus；也可手动 `im-config -w ibus`（旧版 `-n ibus`） |
| 切到 xime 后按 `Super+Space` 没反应 | GNOME 输入源未包含 xime，或 IBus 刚重启引擎尚未就绪 | 看 `gsettings get org.gnome.desktop.input-sources sources`；重新执行 `xime-switch xime`，或切一次窗口焦点 |
| SSH 中跑 `ibus engine xime` 报 `setxkbmap failed` / `Cannot open display ":0"` | SSH 缺少 Xwayland 授权或环境变量 | 用 `env -u DISPLAY ibus engine xime`，或在会话外先从 `systemctl --user show-environment` 补齐 `WAYLAND_DISPLAY`/`DISPLAY`/`XAUTHORITY` 后再执行 |
| 顶栏 `zh` 菜单里没有「切换到 fcitx5」 | 系统未安装 fcitx5，或当前不是 xime 的 IBus 引擎 | 安装 fcitx5；先执行 `xime-switch xime` 确保 xime --ibus 在运行 |
| 切换后旧窗口仍无响应 | 某些长期运行的 shell / 状态栏客户端不会自动重建输入上下文 | 切换一次窗口焦点；KDE/Omarchy 桌面可重启 shell，GNOME 下重新聚焦输入框或重新触发 `Super+Space` |
| `im-config` 报 unknown option | Ubuntu 26.10 的 `im-config 1.1` 改为 `-r/-w`，旧版用 `-m/-n` | `xime-switch` 会自动探测；手工处理时先用 `im-config -h \| grep -q -- '-r '` 判断版本 |

## 6. 相关脚本与配置位置

| 路径 | 作用 |
|---|---|
| `/usr/bin/xime-switch` | 一键切换入口：`xime-switch [xime\|fcitx5]` |
| `/usr/bin/xime-setup` | 安装接线与诊断：`xime-setup --status`、`--restore-prev` |
| `/usr/share/ibus/component/xime.xml` | GNOME 通过它发现 xime IBus 引擎 |
| `~/.config/ibus/bus/*` | IBus 地址文件（切换时会清理空/伪造/死 PID 文件） |
| `~/.config/autostart/org.fcitx.Fcitx5.desktop` | fcitx5 会话自启项；切到 xime 时改名为 `.xime-disabled` |
| `~/.local/share/dbus-1/services/org.fcitx.Fcitx5.service` | 切回 fcitx5 前必须移除的用户级 D-Bus 服务文件 |
| `~/.local/state/xime/xime-gnome-im-config-switched` | `xime-switch xime` 改过 `im-config` 的标记 |
| `~/.local/state/xime/prev-im.env` | 安装前的原输入法快照，卸载/`--restore-prev` 时用于还原 |

更多 GNOME 安装、IBus 地址文件和输入源配置见 [`ubuntu-xime-guide.md`](ubuntu-xime-guide.md)；
输入法协议与三前端架构见 [`xime-key-flow.md`](xime-key-flow.md)。
