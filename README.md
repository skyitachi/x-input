# xime — Wayland 原生中文输入法

[![license](https://img.shields.io/github/license/skyitachi/xime?color=blue)](LICENSE)
[![release](https://img.shields.io/github/v/release/skyitachi/xime)](https://github.com/skyitachi/xime/releases)
[![CI](https://github.com/skyitachi/xime/actions/workflows/ci.yml/badge.svg)](https://github.com/skyitachi/xime/actions/workflows/ci.yml)
[![platform](https://img.shields.io/badge/platform-Wayland%20%2F%20Linux-2f6bff)](docs/xime-app-matrix.md)

中文 · [English](README.en.md)

![xime 候选窗实际运行截图](xime-rs/docs/screenshots/overview.png)

一个直接讲 Wayland 输入法协议（`zwp_input_method_v2` / KWin `zwp_input_method_v1` / IBus）的
中文拼音输入法：**不依赖 fcitx/ibus 框架**，不注入 `GTK_IM_MODULE` / `QT_IM_MODULE`，
装完一个包就能在 KDE / sway / Hyprland / labwc / GNOME 上打中文。

- **一套引擎、三种前端**：Wayland 原生、GNOME 的 IBus 前端（`xime --ibus`）、
  XWayland/X11 的 fcitx5-DBus 前端（`xime --both`），同进程共享解码器、词库与渲染线程
- **自带排序能力**：35 万词条、三阶 Kneser-Ney 语言模型、模糊音与拼写容错、上屏学习
- **候选窗**：Slint 软件渲染，MSIME 风格卡片 / 竖排 / 网格主题，自带彩色 emoji 与英文补全
- **零命令安装与一键切换**：首次安装自动接管并记录原输入法快照（升级不抢回已切走的 fcitx5），卸载自动还原；`xime 设置` 的「输入法切换」页、桌面右键动作、GNOME 顶栏 `zh` 下拉菜单均可一键切回 `fcitx5` / 切回 `xime`
- **许可**：代码 MIT；第三方数据与图形来源见 [THIRD_PARTY.md](THIRD_PARTY.md)

## 安装（推荐：直接下载 Release）

到 [Releases](https://github.com/skyitachi/xime/releases) 下载最新版安装包（当前 v0.11.0）：

```sh
# Debian / Ubuntu（x86_64 用 amd64 包；ARM64 机器下载 arm64 包）
sudo apt install ./xime_0.11.0_amd64.deb
# ARM64（树莓派 / ARM 笔记本 / 服务器）
# sudo apt install ./xime_0.11.0_arm64.deb

# Arch / Omarchy 等（x86_64 / aarch64 各一份）
sudo pacman -U ./xime-0.11.0-1-x86_64.pkg.tar.zst
# ARM64: sudo pacman -U ./xime-0.11.0-1-aarch64.pkg.tar.zst

xime-setup --status     # 查看接线结果与协议自检
```

安装钩子会自动执行 `xime-setup --auto` 完成接线（KDE 写 `kwinrc`；有 systemd 用户会话则启用
`xime.service`；都没有则写会话启动项）。首次安装会在图形会话中自动接管输入法并把原输入法
快照写入 `~/.local/state/xime/prev-im.env`（升级只做无感刷新，不抢回已切走的 fcitx5）；
卸载时按快照自动还原。GNOME 下与 fcitx5 的互切与冲突排查见
[`docs/gnome-wayland-fcitx-switch.md`](docs/gnome-wayland-fcitx-switch.md)，安装与输入源
配置见 [`docs/ubuntu-xime-guide.md`](docs/ubuntu-xime-guide.md)；也可用
`xime-switch xime` / `xime-switch fcitx5` 或在 `xime 设置` 的「输入法切换」页、桌面右键菜单、
GNOME 顶栏 `zh` 下拉菜单一键切换，`xime-setup --status` 显示 IBus/冲突诊断。

**运行要求**：x86_64 或 ARM64（aarch64）Linux + Wayland 会话；deb 依赖 `libc6`、`libfontconfig1`、`libgcc-s1`，
XWayland/X11 应用需要系统里有 `fcitx5-qt` / `fcitx5-gtk` 客户端模块（`xime-setup --auto` 会补装）。
自 0.10.0 起候选窗使用 Slint 软件渲染，主线是宿主 gnu 动态链接构建；早期 musl
纯静态单文件构建已不再维护（仅保留在 git 历史中）。

## 卸载与恢复

输入法属于桌面会话的底层组件，装之前先看一眼怎么退出来：

```sh
xime-switch fcitx5      # 临时切回 fcitx5（没装 fcitx5 用 xime-compat stop 停掉 xime）
sudo apt remove xime    # Arch: sudo pacman -R xime；卸载前会按快照自动还原原输入法
```

如果卸载后桌面仍指向 xime（表现为打不出字或候选窗残留）：

- **KDE**：系统设置 → 键盘 → 虚拟键盘，改回 fcitx5 或留空；或 `xime-setup --remove-kde-default`
- **sway / Hyprland / labwc**：删掉配置文件里带 `# added by xime-setup` 注记的行，重新登录
- **systemd 用户单元**：`systemctl --user disable --now xime.service`
- **残留配置**：`~/.config/xime/`、`~/.local/state/xime/` 可直接删除；安装不会卸载原 fcitx5

## 一句话原理

输入法是 `zwp_input_method_v2` 协议的**一端**，应用是 `zwp_text_input_v3` 的**另一端**，
两者从不直接对话，全部由合成器（KWin / wlroots）转接。所以不需要往任何进程里注入东西，
单包零配置、零环境变量就能工作。覆盖面的边界：合成器不实现输入法协议（GNOME/Mutter）时
原生前端不可用，GNOME 改走内置的 IBus 前端（`xime --ibus`，Mutter 只认 IBus）；
应用在 XWayland 上时走内置的 fcitx5-DBus 前端（`xime --both`，`xime-both` 自动包装），
需搭配推荐安装的 fcitx5 客户端模块（qt/gtk）。Wayland 与 DBus 两个前端在同一进程内
共享 Decoder、上屏历史与 Slint 渲染线程。

候选窗自带**彩色 emoji**：图集在构建期从彩色 emoji 字体烘焙进二进制，运行时同样不加载
任何字体。拼音（`xiaolian`）与英文单词（中文模式下敲 `fire`）都能命中，插在词候选之后的
第一页位置。

配置改动（`[apps]` 规则、候选窗布局/主题/列数）保存后**无需重启输入法**：
Wayland 与 XWayland/DBus 两侧共享同一份运行时配置，已打开的窗口也会在下次
按键/聚焦时生效；`xime --settings` 保存后通过 D-Bus 立即触发重载。

详细机制见 [`docs/xime-key-flow.md`](docs/xime-key-flow.md)。

## 目录结构

| 路径 | 说明 |
|---|---|
| [`xime-rs/`](xime-rs/README.md) | **Rust 版（主攻）**。三包 Cargo Workspace：主包 `xime`（Wayland/DBus/IBus 前端、Slint 外壳、CLI）、`xime-core`（词库/解码/会话状态机/配置，零 GUI 依赖）、`xime-wl`（wire/协议/SHM，仅依赖 libc）。纯 Rust 手写 Wayland 协议 + XKB keymap 解析 + Slint 软件渲染候选窗与设置页；数据文件存放于 `/usr/share/xime/` 运行时只读 `mmap`（可选 `--features embed-data` 单文件内嵌）。动态链接 fontconfig/freetype（deb 声明少量基础 Depends + Recommends fcitx5 客户端模块供 XWayland） |
| [`wayland-ime/`](wayland-ime/README.md) | **C 版（冻结对照）**。同一方案的首版实现，依赖 libwayland-client / libxkbcommon / libm / libc 四个动态库，代码更短、便于审计。**自 2026-11 起冻结：不再添加新功能**，只修 bug 与跟随数据格式对齐 |
| [`docs/`](docs/) | 跨实现文档：全链路原理、应用×合成器兼容矩阵、Slint 迁移、fcitx5 已知问题、联想输入方案 |
| [`fcitx5-preedit-fix/`](fcitx5-preedit-fix/README.md) | fcitx5 空预编辑丢更新的补丁（与 xime 无关，修的是 fcitx5 自身 bug） |
| [`probe-rs/`](probe-rs/) | Wayland 协议探针（实验性质，用纯 Rust `wayland-backend`，目前为空壳） |
| [`.workbuddy/`](.workbuddy/) | WorkBuddy 工具的本地记忆目录，与项目代码无关 |

## 两个实现怎么选

| | C 版（`wayland-ime/`） | Rust 版（`xime-rs/`） |
|---|---|---|
| 运行时依赖 | libwayland-client0、libxkbcommon0 等 4 个 `.so` | 协议层零依赖；Slint 候选窗动态链接 `fontconfig` / `freetype` / `glibc` |
| 构建期依赖 | gcc、wayland-scanner、libwayland-dev、libxkbcommon-dev | cargo + python3 + fontconfig 开发库 |
| 二进制与数据 | 2.7MB（装 6.7MB） | 二进制约 9MB + `/usr/share/xime/*.bin` 46MB 只读 `mmap`（`--features embed-data` 可单文件内嵌） |
| 37 字整句解码 | 9.32ms（14.3 万词库，纯词频） | ~11.5ms（35.2 万词库 + 三阶语言模型） |
| 代码量 | 约 2200 行 C | 约 2.1 万行 Rust（含多前端、Slint 候选窗与设置页） |
| 后续新功能 | **已冻结，不再添加** | 全部新功能在此推进（新词库、模糊音容错、候选窗形态） |

要**绝对最小的依赖面**（不可变镜像、老旧发行版、容器内）选 Rust 版；要**审计尽可能简单**
（代码更短）选 C 版。两者的协议时序与解码算法同源，但 C 版自 2026-11 起冻结，**能力已不再
等价**——词库扩充、当期语料、模糊音与拼写错容错都只在 Rust 版里。C 版现在的角色是最小可
审计的参照实现与回归基准，不是可选的功能对等版本。

## 从源码构建

```sh
# 构建期依赖：cargo（稳定版）、python3、pkg-config + libfontconfig1-dev / libfreetype-dev
cd xime-rs
./build.sh                                  # 生成数据 → 编译 → 单测 → 打包到 dist/
VER=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml)
sudo apt install "./dist/xime_${VER}_$(dpkg --print-architecture).deb"   # 或 sudo pacman -U dist/xime-${VER}-1-$(uname -m).pkg.tar.zst
xime-setup --status
```

重新生成 `data/*.bin`（`scripts/gen-data.sh`）还需要 `python3-opencc` 与系统 CJK 字体；
仓库已带生成好的数据文件，日常构建不必重跑。C 版（`wayland-ime/`）的构建见其 README。

## 能力边界（摘要）

**合成器**：KWin（Plasma 5.26+ / 6.x，必须由 KWin 拉起）、wlroots 系（sway / Hyprland /
labwc / river，`exec xime` 即可）✅；**GNOME/Mutter 走 `--ibus` 前端**（Mutter 不实现
`zwp_input_method_v2`，但它实现了 IBus，装好 component XML 后「设置 → 键盘 → 输入源」
里就能选到「xime 拼音」）。

**应用**：GTK3 / GTK4、Qt5 / Qt6（Wayland 后端）、Chromium / Electron（Ozone Wayland）✅；
XWayland / X11 程序 ❌；部分终端（alacritty 等自处理按键的）❌。

`--both`（`xime-both` 的默认路径）在同一个进程里补上 X11/XWayland、微信 / WPS /
Electron 这几块（代价：与 fcitx5 互斥，且要求系统里有 `fcitx5-qt` / `fcitx5-gtk`
模块）；`--ibus` 前端补上 GNOME / X11（代价：候选窗由 gnome-shell 画，不是自绘）。
IBus 候选窗的 `orientation` 必须上报 0（水平）；传 2（交给系统默认）时 gnome-shell 会排成一列。


本机四个常用应用（Chrome / Konsole / 微信 / WorkBuddy）× KDE 的实测结论见
[`docs/xime-app-matrix.md`](docs/xime-app-matrix.md)。

## 文档索引

| 文档 | 内容 |
|---|---|
| [`docs/xime-key-flow.md`](docs/xime-key-flow.md) | 从按键到汉字的全链路：启动期四步拿到键盘、一个按键的六步、引擎 N-best 解码、与 fcitx5 逐项对照 |
| [`docs/xime-app-matrix.md`](docs/xime-app-matrix.md) | Chrome / Konsole / 微信 / WorkBuddy 在 KDE 与 Hyprland 下能否用 xime（实测 + 判定模型） |
| [`docs/slint-ui.md`](docs/slint-ui.md) | `feat/slint-ui` 分支：候选窗从手写软光栅迁移到 Slint 的约束、尺寸/缩放、验证 |
| [`docs/fcitx5-known-issues.md`](docs/fcitx5-known-issues.md) | fcitx5 自身的问题清单（与 xime 无关），含空预编辑丢更新的根因与补丁 |
| [`docs/xime-association.md`](docs/xime-association.md) | 上屏后联想：搜狗的四层流水线与熵触发、`ngram.bin` 前向索引的复用、缺的 `val_str`/`assoc` 两张表 |
| [`docs/ubuntu-xime-guide.md`](docs/ubuntu-xime-guide.md) | Ubuntu 26.10 / GNOME 51 三步启用：装包 → `ibus restart` → 加输入源，含 SSH 下 `IBUS_ADDRESS` 与排错表 |
| [`docs/gnome-wayland-fcitx-switch.md`](docs/gnome-wayland-fcitx-switch.md) | GNOME Wayland 下在 xime（IBus）与 fcitx5 之间一键/手工切换、冲突根因、验证清单与排错 |
| [`CONTRIBUTING.md`](CONTRIBUTING.md) | 参与方式：如何报告问题、提交 PR、补词与改数据的约定 |
| [`CHANGELOG.md`](CHANGELOG.md) | 版本变更记录 |
| [`docs/internal/`](docs/internal/) | 历史施工计划与内部设计稿（AI 辅助产出，归档备查，非用户文档） |
| [`xime-rs/README.md`](xime-rs/README.md) | Rust 版完整说明：零依赖的来龙去脉、三种候选窗形态、主题、英文补全、简繁 |
| [`wayland-ime/README.md`](wayland-ime/README.md) | C 版完整说明（已冻结）：词库来源、代价模型、协议时序、构建验证 |

## 代码约定

- 函数名、测试函数名一律用**英文 snake_case**，不允许中文命名的函数（中文注释、断言消息、
  字符串字面量不受限）。
- **C 版（`wayland-ime/`）冻结**：不再添加新功能，只接受 bug 修复与数据格式对齐（改
  `dict.bin` 布局时同步重建 `src/dict_gen.h`）。新能力一律在 `xime-rs/` 实现，不要为
  「两边对齐」而往 C 版加代码。

## 协议与数据来源

- 协议 XML vendored 在 `xime-rs/` 与 `wayland-ime/proto/vendor/`，构建期不再依赖
  `wayland-protocols` 包。
- 词库来自可再分发的 MIT 数据（`mozillazg/pinyin-data`、`phrase-pinyin-data`、
  `fxsjy/jieba` 词频、`hermitdave/FrequencyWords`），外加**清华开放词表**
  （`thunlp/THUOCL`，MIT，提供「这确实是个词」的证据）和**中文维基百科 dump**
  （CC BY-SA 4.0，只统计词频、不分发原文）。
- 还有一份**自带的人工补充词表** `wayland-ime/tools/extra-words.txt`（新词与词频修正），
  构建期由 `tools/mkdict.py` 编译进二进制。加词流程见
  [`xime-rs/README.md`](xime-rs/README.md) 的「六点五、扩充词库」。
- 当期语料是**可选**的：`modern_freq.txt` 不存在时自动退回双源（2014 语料），
  词库仍能构建，只是新词要人工补。流程见「六点六、当期语料」。
- 各数据文件的上游、署名与许可义务见 [`THIRD_PARTY.md`](THIRD_PARTY.md)：
  含维基百科统计的 `dict.bin` / `ngram.bin` / `val_map.bin` 按 CC BY-SA 4.0 分发，
  `emoji-vec.bin`（Twemoji）按 CC BY 4.0，字形与 emoji 点阵随字体 OFL 1.1。
- `msime-dictionary` 的词库数据**不包含**在本仓库或发布产物中（其许可为混合且含 GPL，
  `tools/msime2txt.py` 只是默认关闭的本地导入脚本）。
- Rust 版的语言模型（`xime-rs/data/ngram.bin`）也用同一份维基语料统计：三阶
  modified Kneser-Ney 平滑 + ARPA 回退链，语义与 kenlm 一致，只存概率与回退权重，
  不分发原文。C 版（冻结）只有词频，没有上下文模型。

## 致谢

感谢 [MSIME](https://msime.app/) 及其开源项目
[`metasequoiaime/msime`](https://github.com/metasequoiaime/msime) 在候选窗界面风格、
皮肤主题、学习与词库数据处理等方面提供的参考与启发。

## 许可

- 源代码、脚本与工具：`MIT`，见 [LICENSE](LICENSE)
- 词库 / 语言模型 / 字体点阵 / emoji 等数据文件：随上游许可，见 [THIRD_PARTY.md](THIRD_PARTY.md)
- 欢迎 issue 与 PR；提交前请先读 [`xime-rs/README.md`](xime-rs/README.md) 的代码约定
