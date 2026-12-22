# Ubuntu 26.10 / GNOME 51 安装与启用指南

在 Ubuntu 上用 xime 只有三步：**装包 → `ibus restart` → 加输入源**。前两步决定
「引擎存不存在」，第三步决定「它会不会被用到」。三步少任何一步，表现都是
「装了但没反应」。

本文按实测环境写：Ubuntu 26.10（Stonking Stingray）、GNOME Shell 51.0、
IBus 1.5.34、KVM 虚拟机、xime 0.3.10。

---

## 0. 先理解一件事：GNOME 下走的不是 Wayland 前端

xime 主线是直接实现 `zwp_input_method_v2/v1` 的 Wayland 输入法，**Mutter 没有实现
这个协议**，所以在 GNOME 里那条路根本接不上。xime 用 IBus 前端兜底：

| 项 | KDE / wlroots | Ubuntu GNOME |
|---|---|---|
| 前端 | 自实现 im-v2 | `xime --ibus` |
| 谁拉起进程 | KWin / `exec xime` | `ibus-daemon` 按需拉起 |
| 谁画候选窗 | xime（Slint 自绘） | gnome-shell 的 ibus 面板 |
| 候选窗横竖排 | `config.ini` 的 `layout` | 上报的 `IBusLookupTable.orientation`，**0 才是横排** |
| 谁来切换 | Shift / `xime-switch` | GNOME 输入源 `Super+Space`（Shift 也管中英） |

由此带来两个「不要照搬」的地方：

- `~/.config/xime/config.ini` 里的 `layout` / 主题只管**自绘**候选窗，GNOME 下无效；
- GNOME 下真正干活的进程是 `xime --ibus`，另有一个 `xime --dbus`（XWayland /
  fcitx5 客户端用）可能存在，两者共存无害。

---

## 1. 安装

### 1.1 用 deb 包（推荐）

```sh
sudo apt install ./xime_0.3.10_amd64.deb
```

**为什么是 `apt install ./x.deb` 而不是 `dpkg -i`**：包的 `Depends` 只有
`libc6 / libfontconfig1 / libgcc-s1`（Slint 用系统字体，动态链 fontconfig），
XWayland 应用（微信、WPS 等）要靠 `Recommends: fcitx5-frontend-all`。`apt` 会装
Recommends，`dpkg -i` 不装。只打算用 GNOME 原生应用的话两者都行。

装完先看版本，确认打进系统的是新构建：

```sh
xime --version          # xime 0.3.10
```

### 1.2 从源码

```sh
cd xime-rs
cargo build --release
./packaging/build-deb.sh            # 产物 dist/xime_<ver>_amd64.deb
sudo apt install ./dist/xime_<ver>_amd64.deb
```

注意 `build-deb.sh` 打的是 `target/release/xime` 这份；如果 `~/.local/bin/xime`
里还留着手工拷的旧版本，`PATH` 会让 `xime --version` 显示旧号，以
`/usr/bin/xime` 为准。

### 1.3 包在系统里落了什么

| 路径 | 作用 |
|---|---|
| `/usr/bin/xime` | 主二进制（Wayland 前端 / `--ibus` / `--dbus` 三合一） |
| `/usr/bin/xime-both` | 启动器：同时拉起 Wayland 前端与 DBus 前端 |
| `/usr/bin/xime-setup` | 接线脚本（KDE / systemd / wlroots）；`--status` 看结果 |
| `/usr/bin/xime-switch` | 与 fcitx5 互相切换 |
| `/usr/share/ibus/component/xime.xml` | **GNOME 靠它发现引擎**（`org.freedesktop.IBus.Xime` / engine `xime`） |
| `/usr/lib/systemd/user/xime.service` | 用户单元（`WantedBy=graphical-session.target`） |
| `/etc/xdg/autostart/xime.desktop` | 会话自启，带 `NotShowIn=KDE;GNOME` |
| `/usr/share/applications/xime-settings.desktop` | `xime 设置` 入口，带「切换到 xime / 切换到 fcitx5」桌面右键 Actions |
| `/usr/share/doc/xime/config.ini.example` | 候选窗外观样例 |

`postinst` 在安装时会写 `/etc/xdg/kwinrc` 系统默认值，并以 `$SUDO_USER` 身份运行
`xime-setup --auto --first-install --quiet`（升级时改为 `--auto --upgrade --quiet`）。
首次安装会先把原输入法快照写入 `~/.local/state/xime/prev-im.env`（幂等不覆盖），
再在可连通的图形会话中自动调用 `xime-switch xime` 接管输入法；无头 SSH / 容器 /
沙箱环境会自动跳过热切换，不会让 `apt install` 失败。升级只做无感刷新，若用户已
主动切到 `fcitx5` 则保持原状；卸载时 `prerm` 会按快照自动还原（见下文）。

### 1.4 自检

```sh
xime --version
ls -l /usr/share/ibus/component/xime.xml
```

---

## 2. `ibus restart`

### 2.1 为什么非做不可

两个原因叠加，不重启就「装了等于没装」：

1. **组件缓存**：`ibus-daemon` 在启动时扫一遍 `/usr/share/ibus/component/*.xml`，
   把引擎列表缓存住。新装的 `xime.xml` 它看不见，输入源列表里就不会有「xime 拼音」。
2. **旧 inode 还在跑**：升级时 `dpkg` 是「写新文件再改名覆盖」，已在运行的
   `xime --ibus` 进程仍然映射着**被删掉的旧文件**。`/proc/<pid>/exe` 会显示
   `/usr/bin/xime (deleted)`，跑的是旧代码——这就是「升了版本但行为没变」的典型原因。

### 2.2 命令

用**普通用户**身份，不要加 sudo（要重启的是你自己的 ibus-daemon）：

```sh
ibus restart
```

### 2.3 验证四件套

```sh
ibus engine                                  # 期望：xime
ibus list-engine | grep -i xime              # 期望：xime - xime 拼音
ps -eo pid,cmd | grep '[x]ime'               # 期望：/usr/bin/xime --ibus
md5sum /usr/bin/xime /proc/<pid>/exe         # 两个哈希必须相同
```

哈希那行是最硬的证据：只比版本号不够，旧进程照样能报出版本号。

### 2.4 SSH 远程时的坑

`ibus` 命令行工具按 `libibus` 的规则去 `~/.config/ibus/bus/` 找地址文件：
**Wayland 下优先读 `$WAYLAND_DISPLAY`**（取 basename，如 `wayland-0`，对应
`<machine-id>-unix-wayland-0`），为空时才回退到 `$DISPLAY`（去掉 `:` 与 `.screen`，
如 `:0` / `:0.0` → `0`，对应 `<machine-id>-unix-0`）。SSH 会话里这两个变量通常
都是空的，于是所有子命令集体失败：

```
(process:5893): IBUS-CRITICAL **: ibus_bus_get_global_engine: assertion 'IBUS_IS_BUS (bus)' failed
No engine is set.
```

补上会话环境与地址即可（GNOME Wayland 里通常 `WAYLAND_DISPLAY=wayland-0`、
`DISPLAY=:0`，即使两者都有也以 `WAYLAND_DISPLAY` 为准）：

```sh
export XDG_RUNTIME_DIR=/run/user/$(id -u)
export WAYLAND_DISPLAY=wayland-0
export IBUS_ADDRESS=$(grep -h '^IBUS_ADDRESS=' ~/.config/ibus/bus/*-unix-wayland-0 | tail -n1 | cut -d= -f2-)
```

> 0.11.0 起 `xime --ibus` 自己也会优先看 `WAYLAND_DISPLAY`，并校验地址文件里的
> `IBUS_DAEMON_PID` 是否存活、跳过 fcitx5 写入的 `fcitx_random_string` 伪造文件。

在 SSH 里执行 `ibus engine xime` 时，IBus 还会调用 `setxkbmap` 同步 XKB 布局。
如果环境里带了 `DISPLAY=:0` 却没有 Xwayland 授权文件，会看到告警并返回 1
（引擎往往已经切换，`ibus engine` 会显示 `xime`）：

```
IBUS-WARNING **: main.vala:541: Execute setxkbmap failed: Authorization required, but no authorization protocol specified
Cannot open display ":0"
```

两种处理方式：

```sh
# 1) 带上真实的 Xwayland 授权文件
ls /run/user/$(id -u)/.mutter-Xwaylandauth.*
export XAUTHORITY=/run/user/$(id -u)/.mutter-Xwaylandauth.XXXXXX
ibus engine xime

# 2) 或者去掉 DISPLAY，只走 Wayland 地址文件
env -u DISPLAY ibus engine xime
```

还查不到引擎时，重建一次缓存再试：

```sh
ibus write-cache              # 重建 registry 缓存（加 --system 写系统级缓存）
ibus restart
```

---

## 3. 添加输入源

`ibus restart` 之后引擎才存在；这一步是让 GNOME 真的用它。

### 3.1 图形界面

**设置 → 键盘 → 输入源 → `+` → 中文 → xime 拼音 → 添加**

加完在顶栏（或 `Super+Space`）能看到中英两个源。GNOME 51 把输入源放在「键盘」
面板里，不再在「区域与语言」下。

### 3.2 命令行（等价，适合远程 / 重装后一键恢复）

```sh
gsettings set org.gnome.desktop.input-sources sources "[('xkb', 'us'), ('ibus', 'xime')]"
gsettings set org.gnome.desktop.input-sources mru-sources "[('ibus', 'xime'), ('xkb', 'us')]"
```

`sources` 是完整列表，会覆盖原有条目：已经配了别的输入法时，要把它们一起写进去，
否则会被顶掉。`mru-sources` 记「最近用过」，决定 `Super+Space` 的初始顺序。

### 3.3 验证

```sh
gsettings get org.gnome.desktop.input-sources sources
# [('xkb', 'us'), ('ibus', 'xime')]

ibus engine        # 切到中文后：xime；切到英文后：xkb:us::eng
```

---

## 如果系统此前装过 fcitx5（GNOME 冲突处理与切换）

> 完整的一键/图形入口、切换机理、验证清单与排错见独立文档
> [`gnome-wayland-fcitx-switch.md`](gnome-wayland-fcitx-switch.md)；本节保留最小上手步骤。

GNOME 里 xime 走 IBus 前端，而 fcitx5 的 `ibusfrontend` 插件也会注册并抢占
`org.freedesktop.IBus`、`org.freedesktop.IBus.Panel`、`org.freedesktop.portal.IBus`。
一旦 fcitx5 起来，systemd 托管的 `org.freedesktop.IBus.session.GNOME.service`
（`Type=dbus BusName=org.freedesktop.IBus`）会因总线名丢失而退出，`ibus-daemon`
和它拉起的 `xime --ibus` 一起消失，表现为 `ibus list-engine` 只告警、`ibus engine`
显示 `No engine is set.`。此外 fcitx5 会把 `~/.config/ibus/bus/` 下的
`*-unix-0` 与 `*-unix-wayland-0` 改写成：

```
IBUS_ADDRESS=unix:path=/run/user/1000/bus,fcitx_random_string=...
IBUS_DAEMON_PID=<fcitx5 pid>
```

几个容易误判的点：

- **真 `ibus-daemon` 使用私有总线 `~/.cache/ibus/dbus-...` 是正常设计**，不是降级或
  异常；地址文件里的 `IBUS_ADDRESS=unix:path=.../.cache/ibus/dbus-...` 才是对的。
- **手动后台启动 `ibus-daemon` 必须带 `-d`**。`sh -c 'ibus-daemon --xim --panel=disable &'`
  这类写法在父 shell 退出时会因 `PR_SET_PDEATHSIG` 静默秒退（没有任何报错，只留下
  一个 PID 已死的地址文件），客户端随后报 `Can't connect to IBus.` 或
  `IBUS_IS_BUS (bus) assertion failed`。优先用
  `systemctl --user restart org.freedesktop.IBus.session.GNOME.service`，兜底用
  `ibus-daemon -drx --panel=disable`。
- **fcitx5 残留的 `*-unix-0` 会干扰 `xime --ibus`**（0.11.0 前）：GNOME Wayland 同时
  设置 `DISPLAY=:0` 与 `WAYLAND_DISPLAY=wayland-0`，旧版 `display_suffix` 先看
  `DISPLAY` 误读残留的 `*-unix-0`，解析 `fcitx_random_string` 失败，导致
  `ibus engine xime` 卡 15 秒超时。0.11.0 已改为 `WAYLAND_DISPLAY` 优先并校验 PID/地址
  合法性，检测到存活的 fcitx5 劫持还会直接提示运行 `xime-switch xime`。

### 一键切换（推荐）

```sh
xime-switch xime        # 停 fcitx5 → 清理残留 bus 文件 → 重启 IBus 服务 → 确认 xime 引擎
xime-switch fcitx5      # 停 xime（含 xime.service 与用户级 D-Bus 服务文件）→ 停 IBus → 起 fcitx5
xime-setup --status     # 查看 org.freedesktop.IBus 持有者、IBus 单元状态与冲突诊断
```

`xime-switch xime` 在 GNOME 下会：停止 fcitx5（必要时强杀）、重命名
`~/.config/autostart/org.fcitx.Fcitx5.desktop` 为 `.xime-disabled`、在 `im-config -r`
（旧版 `-m`）含 fcitx 时执行 `im-config -w ibus`（旧版 `-n ibus`）并记下状态标记、
清理 `~/.config/ibus/bus/` 下空/伪造/死 PID 文件、写入 `sources` 并同步生成把
`('ibus', 'xime')` 放在第一位的 `mru-sources`，然后重启
`org.freedesktop.IBus.session.GNOME.service`（无 systemd 时回退
`ibus-daemon -drx --panel=disable`）、必要时 `ibus write-cache` 并再次重启 IBus 服务，
等待 GNOME 自动切到 `xime` 引擎（无需手工 `ibus engine xime`）。

`xime-switch fcitx5` 会先停 `xime.service` 并删除
`~/.local/share/dbus-1/services/org.fcitx.Fcitx5.service`（否则 `fcitx5 -d` 会报
`Unable to request dbus name`），再停 IBus 单元并清理 `xime --ibus`，恢复被停用的
fcitx5 自启项与 `im-config` 设置，最后启动 fcitx5 并确认它接管
`org.fcitx.Fcitx5` 与 `org.freedesktop.IBus`。若在 SSH 里执行时缺少
`WAYLAND_DISPLAY` / `DISPLAY` / `XAUTHORITY`，脚本会先从
`systemctl --user show-environment` 补齐并导出，避免拉起无头的 fcitx5。

### 完整手工步骤（等价）

从 fcitx5 切回 IBus + xime：

```sh
pkill -x fcitx5                       # 有 systemd 单元就先 disable --now
# 若 ~/.config/autostart/org.fcitx.Fcitx5.desktop 存在，改名停用
# 若 im-config -r（旧版 -m）含 fcitx：im-config -w ibus（旧版 -n ibus）
rm -f ~/.config/ibus/bus/*            # 清掉空/伪造/死 PID 的地址文件
gsettings set org.gnome.desktop.input-sources sources "[('xkb', 'us'), ('ibus', 'xime')]"
gsettings set org.gnome.desktop.input-sources mru-sources "[('ibus', 'xime'), ('xkb', 'us')]"  # xime 放首位
systemctl --user restart org.freedesktop.IBus.session.GNOME.service
sleep 2
ibus write-cache && ibus restart
sleep 2
ibus list-engine | grep -i xime       # 应出现 xime - xime 拼音
ibus engine xime                      # SSH 下记得带 XAUTHORITY 或 env -u DISPLAY
gsettings get org.gnome.desktop.input-sources sources   # 确保包含 ('ibus', 'xime')
```

从 xime 切到 fcitx5：

```sh
systemctl --user disable --now xime.service        # 释放 org.fcitx.Fcitx5
rm -f ~/.local/share/dbus-1/services/org.fcitx.Fcitx5.service
systemctl --user stop org.freedesktop.IBus.session.GNOME.service
pkill -x xime 2>/dev/null || true                  # 清理残留 xime --ibus
# 若之前改过 im-config：im-config -w fcitx5（旧版 -n fcitx5）；若改过自启项：改回原名
fcitx5 -d
sleep 2
busctl --user list | grep -E 'Fcitx|IBus'          # Fcitx5 与 freedesktop.IBus 都应由 fcitx5 持有
```

> **`im-config` 参数版本差异**：Ubuntu 26.10 自带 `im-config 1.1`，查询配置用
> `im-config -r`、写入用 `im-config -w <name>`；旧版（≤ 1.0）使用 `im-config -m` /
> `im-config -n <name>`。直接对 1.1 执行 `-m` 会报 `im-config: E: unknown option: -m`。
> `xime-switch` 与 `xime-setup` 已自动探测帮助信息并兼容两套参数。

---

## 零命令安装即用、一键切回原输入法（0.11.0+）

### 首次安装自动接管与快照

`sudo apt install ./xime_0.11.0_amd64.deb` 或 `sudo pacman -U ...` 后：

1. `xime-setup --auto --first-install` 先把原输入法状态写入
   `~/.local/state/xime/prev-im.env`（`PREV_DESKTOP`、`PREV_IM`、`PREV_GNOME_SOURCES`、
   `PREV_GNOME_MRU`、`PREV_KWIN_IM`、`PREV_IM_CONFIG`，重复安装/升级绝不覆盖）；
2. 完成原有接线（KDE `/etc/xdg/kwinrc`、systemd 用户单元 / wlroots 自启项）；
3. 若当前图形会话可连通，自动调用 `xime-switch xime`：GNOME 下停 `fcitx5`、
   备份停用其自启项、切换 `im-config`、清理残留 bus 文件、写入保留原布局的
   `sources` 与置顶 `('ibus', 'xime')` 的 `mru-sources`、重启
   `org.freedesktop.IBus.session.GNOME.service` 并自动激活 `xime`；KDE 写入用户
   `~/.config/kwinrc` 并通知 KWin 热加载。

升级时走 `--auto --upgrade`：GNOME 下若当前是 `ibus-daemon` 就刷新 `ibus write-cache`
并重启 IBus 服务（避免旧 deleted inode 残留）；若当前是 `fcitx5` 则保持原状，
**绝不抢回**用户主动切走的 fcitx5。手动命令：

```sh
xime-setup --auto --first-install     # 首次安装/手动接管（幂等，不覆盖已有快照）
xime-setup --auto --upgrade           # 升级无感刷新
xime-setup --restore-prev             # 按快照还原原输入法
```

### 卸载自动还原

卸载时 `prerm` 会在删除 `/usr/bin/xime-setup`、`/usr/bin/xime-switch` 之前以
`$SUDO_USER` 身份执行 `xime-setup --restore-prev --quiet || true`（仅 `remove`，
升级不触发）：停用并停止 `xime.service`、删除用户级
`~/.local/share/dbus-1/services/org.fcitx.Fcitx5.service`，然后：

- 原输入法是 `fcitx5`：有图形会话就调用 `xime-switch fcitx5` 恢复 fcitx5 自启项、
  `im-config` 与进程；无图形/无头环境至少手动恢复自启项、`im-config` 与 KDE
  `kwinrc`；GNOME 下移除 `sources` / `mru-sources` 中的 `('ibus', 'xime')`；
- 原输入法不是 `fcitx5`：GNOME 下清理输入源中的 xime（优先还原快照）并重启活跃的
  IBus 服务；KDE 下若 `InputMethod` 仍指向 xime 则按快照还原/清空并 `--notify`。

全过程容错 `|| true`，无头 SSH / 容器 / 沙箱下静默跳过，不会阻断 `apt remove`。

### GUI 一键切换（设置页 / 桌面右键 / GNOME 顶栏菜单）

- **`xime 设置`**：第一分组「输入法切换」实时显示「当前输入法」（含系统是否已安装
  fcitx5），下方两个按钮「切换到 xime」「切回 fcitx5」；点击后执行
  `xime-switch xime|fcitx5`，结果显示在底部状态栏（成功绿字 / 失败红字），并自动
  刷新当前输入法状态。快捷键 `Ctrl+1/2/3/4` 可在四个分组间切换。
- **桌面右键菜单**：`xime-settings.desktop` 增加了 `Actions=SwitchXime;SwitchFcitx5;`，
  在支持桌面 Actions 的启动器/文件管理器里可右键选择「切换到 xime」/「切换到 fcitx5」。
- **GNOME 顶栏 `zh` 菜单**：`xime --ibus` 引擎会向 `gnome-shell` 注册
  `IBusProperty` 列表——「xime 设置…」（打开 `xime --settings`）以及系统已安装
  fcitx5 时的「切换到 fcitx5」（调用 `xime-switch fcitx5`）。点击操作以异步子进程
  执行，不阻塞 IBus 的 D-Bus 回调。

---

## 4. 用法速查

| 操作 | 按键 |
|---|---|
| 切换输入源（英文 ↔ 中文） | `Super+Space` |
| xime 内部切中英（不换输入源） | 单击 `Shift`，光标处闪一下 `中` / `EN` |
| 中文模式打大写字母 | `Shift` + 字母，直接上屏大写（不会进拼音串） |
| 简繁切换 | `Ctrl+Shift+F` |
| 上一页 / 下一页 | `-` 或 `PageUp` / `=` 或 `PageDown` |
| 选候选 | 数字键 `1`–`9`；空格取首选 |

拼音串支持全拼、简拼（`nh` → 你好）、尾部音节补全（`nih` → 你好）、整句解码
（`jintiantianqihenhao` → 今天天气很好）。

---

## 5. 排错对照表

| 现象 | 原因 | 处理 |
|---|---|---|
| 候选窗排成一列 | 0.3.9 之前把 fcitx 的 `layout=2` 传给了 IBus；IBus 里 2 是「交给系统默认」，gnome-shell 默认竖排 | 升到 ≥0.3.9（`IBUS_ORIENTATION_HORIZONTAL = 0`），再 `ibus restart` |
| 按 Shift 不切中英，只能用 `Ctrl+Space` | 0.3.9 之前 IBus 前端没实现 Shift 单击判定 | 同上，升到 ≥0.3.9 |
| 升级了但行为没变 | 忘了 `ibus restart`，旧进程还在跑被删的 inode | `ibus restart`，比对 `/proc/<pid>/exe` 哈希 |
| 输入源列表里找不到「xime 拼音」 | `ibus-daemon` 没读到 `xime.xml` | `ls /usr/share/ibus/component/xime.xml`；`ibus write-cache && ibus restart` |
| `ibus` 命令报 `IBUS_IS_BUS (bus)` 断言失败 | SSH 下 `WAYLAND_DISPLAY` / `DISPLAY` 为空，找不到 bus 地址 | 导出 `WAYLAND_DISPLAY` 与 `IBUS_ADDRESS`（见 2.4） |
| `ibus list-engine` 报 `Unknown interface org.freedesktop.IBus or property Engines`，`ibus engine` 显示 `No engine is set.` | fcitx5 的 `ibusfrontend` 抢占了 `org.freedesktop.IBus` 并杀掉 `ibus-daemon` | 运行 `xime-switch xime`（或停 fcitx5、清 bus 文件后重启 `org.freedesktop.IBus.session.GNOME.service`） |
| `xime --ibus` 报 `IBus 地址无法解析（...fcitx_random_string=...）: Invalid address`；`ibus engine xime` 卡 15 秒 `Set global engine failed: Timeout was reached` | 残留 `*-unix-0` 含 fcitx5 伪造地址，旧版优先看 `DISPLAY=:0` 误选；0.11.0 已修复 | 升到 ≥0.11.0；或 `rm -f ~/.config/ibus/bus/* && systemctl --user restart org.freedesktop.IBus.session.GNOME.service` |
| `sh -c 'ibus-daemon ... &'` 后进程秒退且无报错，客户端报 `Can't connect to IBus.` | 手动后台启动未带 `-d`，父 shell 退出触发 `PR_SET_PDEATHSIG` | 用 `systemctl --user restart org.freedesktop.IBus.session.GNOME.service` 或 `ibus-daemon -drx --panel=disable` |
| SSH 下 `ibus engine xime` 报 `Execute setxkbmap failed: Authorization required` 且返回 1 | 继承了 `DISPLAY=:0` 但缺 Xwayland 授权文件 | 设置 `XAUTHORITY=/run/user/$(id -u)/.mutter-Xwaylandauth.*`，或 `env -u DISPLAY ibus engine xime`（见 2.4） |
| 有两个 `xime` 进程（`--dbus` + `--ibus`） | 之前的 `xime-setup` 把 `xime.service` enable 了；GNOME 不需要 Wayland 前端 | `systemctl --user disable --now xime.service`（`--ibus` 那份由 ibus 自己管） |
| 候选窗位置偶尔不贴光标 | IBus 前端只应答 `SetCursorLocation`、不用它（位置由 gnome-shell 自己算） | 已知限制；要自绘定位得用支持 im-v2 的合成器（KDE / wlroots） |

---

## 6. 卸载

```sh
sudo apt remove xime
ibus restart
```

`xime.xml` 随包删除，引擎从列表消失；输入源条目可能残留，重启会话或在设置里手动移除。
