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
| `/usr/share/doc/xime/config.ini.example` | 候选窗外观样例 |

`postinst` 只做两件事：写 `/etc/xdg/kwinrc` 的系统默认值（GNOME 无影响），
以及以 `$SUDO_USER` 身份跑 `xime-setup --auto`。后者在 GNOME 分支**只打印提示、
不改任何用户配置**——所以装完不会自动加输入源，第 3 步必须手做。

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

`ibus` 命令行工具靠 `$DISPLAY` 去 `~/.config/ibus/bus/` 找地址文件
（文件名形如 `<machine-id>-unix-wayland-0`）。SSH 会话里 `DISPLAY` 是空的，
于是所有子命令集体失败：

```
(process:5893): IBUS-CRITICAL **: ibus_bus_get_global_engine: assertion 'IBUS_IS_BUS (bus)' failed
No engine is set.
```

补上地址即可：

```sh
export XDG_RUNTIME_DIR=/run/user/$(id -u)
export IBUS_ADDRESS=$(grep '^IBUS_ADDRESS=' ~/.config/ibus/bus/*-unix-wayland-0 | cut -d= -f2-)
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
| `ibus` 命令报 `IBUS_IS_BUS (bus)` 断言失败 | SSH 下 `DISPLAY` 为空，找不到 bus 地址 | 导出 `IBUS_ADDRESS`（见 2.4） |
| 有两个 `xime` 进程（`--dbus` + `--ibus`） | 之前的 `xime-setup` 把 `xime.service` enable 了；GNOME 不需要 Wayland 前端 | `systemctl --user disable --now xime.service`（`--ibus` 那份由 ibus 自己管） |
| 候选窗位置偶尔不贴光标 | IBus 前端只应答 `SetCursorLocation`、不用它（位置由 gnome-shell 自己算） | 已知限制；要自绘定位得用支持 im-v2 的合成器（KDE / wlroots） |

---

## 6. 卸载

```sh
sudo apt remove xime
ibus restart
```

`xime.xml` 随包删除，引擎从列表消失；输入源条目可能残留，重启会话或在设置里手动移除。
