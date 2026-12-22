# 更新日志

本项目遵循语义化版本（主版本在 1.0 前：次版本号用于功能与行为变更，修订号用于修复）。
下载见 [Releases](https://github.com/skyitachi/xime/releases)。

## [0.11.0] - 2026-12-22

### 新增
- GNOME Wayland 下 `xime-switch xime` / `xime-switch fcitx5` 支持：停用/切换 fcitx5、清理残留 IBus 地址文件、重启 `org.freedesktop.IBus.session.GNOME.service`（无 systemd 时回退到带 `-d` 的 `ibus-daemon`）、按需切换 `im-config` 并管理 fcitx5 自启项；切回 xime 时同步写入置顶 `('ibus','xime')` 的 `mru-sources` 并自动激活 `xime` 引擎，无需手工 `ibus engine xime`。SSH 下会自动从 `systemctl --user show-environment` 补齐 `WAYLAND_DISPLAY`/`DISPLAY`/`XAUTHORITY`，并兼容 `im-config 1.1` 的 `-r`/`-w` 与旧版 `-m`/`-n`。
- **零命令首次安装接管与卸载还原**：`postinst` 首次安装自动执行 `xime-setup --auto --first-install`，先在 `~/.local/state/xime/prev-im.env` 记录原输入法快照（幂等不覆盖），再自动调用 `xime-switch xime` 接管；升级走 `--upgrade`，只刷新缓存/重启 IBus（若用户已主动切到 fcitx5 则保持不动）；卸载时 `prerm` 执行 `--restore-prev` 按快照还原原输入法（fcitx5 自启项、`im-config`、GNOME 输入源、KDE `kwinrc` 等），无头 SSH/容器环境静默跳过，绝不让 apt 失败。Arch 的 `xime.install` 同步增加 `post_upgrade` 与 `pre_remove` 还原。
- **GUI 一键切换输入法**：`xime 设置` 新增第一分组「输入法切换」，实时显示当前输入法（标注 fcitx5 是否已安装）并提供「切换到 xime」「切回 fcitx5」按钮，执行结果回显在底部状态栏并自动刷新；`xime-settings.desktop` 增加桌面右键菜单 Actions；GNOME 顶栏 `zh` 下拉菜单注册 `IBusProperty`（`xime 设置…`，以及系统装有 fcitx5 时的 `切换到 fcitx5`），点击异步执行不阻塞 D-Bus。
- `xime-setup --status` 新增 GNOME / IBus 专属诊断：显示 `org.freedesktop.IBus` 持有者、`org.freedesktop.IBus.session.GNOME.service` 状态，检查 fcitx5 劫持、`im-config`、`fcitx_random_string` 残留与输入源中的 `xime`；`--auto` 在 GNOME 下提示冲突。

### 修复
- 修复 GNOME Wayland 同时存在 `DISPLAY` 与 `WAYLAND_DISPLAY` 时 `xime --ibus` 误读残留 `*-unix-0` 地址导致 `Invalid address`、`ibus engine xime` 超时的问题：display 后缀优先 `WAYLAND_DISPLAY`（与 libibus 对齐），并校验地址文件 PID 存活与 zbus 合法性，忽略 fcitx5 写入的 `fcitx_random_string` 伪造地址。
- 检测到存活的 fcitx5 正在占用 `org.freedesktop.IBus` 时输出明确中文提示与恢复命令，不再暴露底层解析错误。
- `xime-setup --status` 在无 fcitx5 systemd 单元的发行版（如 Ubuntu 26.10）上不再误报 `fcitx5=未安装`，改为区分 `已装（无 systemd 单元）`。

### 文档
- 更新 Ubuntu 26.10 指南：修正 2.4 节 `WAYLAND_DISPLAY` 优先级与 SSH 下 `XAUTHORITY` 提示，新增 fcitx5 冲突处理与切换章节，并补充排错表条目。

## [0.10.2] - 2026-12-21

### 新增
- **ARM64（aarch64）支持**：GitHub Actions 增加 `ubuntu-24.04-arm` 原生构建矩阵，产出
  `xime_<ver>_arm64.deb` 与 `xime-<ver>-1-aarch64.pkg.tar.zst`（CI artifact 名 `xime-arm64`）。
- `packaging/build-deb.sh` / `build-arch.sh` 按 `uname -m` 自动选择包架构（支持 `XIME_ARCH` 覆盖）；
  `xime-compat` 的 fcitx5 客户端模块探测改用当前架构的 multiarch 路径（aarch64-linux-gnu 等）。

## [0.10.1] - 2026-12-20

### 修复
- 词库补回「本机」等常用词（移除 msime 词源后丢失，`extra-words.txt` 新增 `本机 ben ji 30000`），重建 `dict/ngram/val_map/zh/atlas/emoji` 数据。
- `cargo test` 固定读取仓库内 `data/`（`XIME_DATA_DIR`），不再在本机已装旧版时误读 `/usr/share/xime` 而出现「本地过、CI 挂」。
- 恢复 `womenyihui` 上下文消歧的回归断言与 top5 守卫。

### 工程
- 新增 GitHub Actions CI：Ubuntu 上跑全部测试、构建并打 `.deb` 上传 artifact。
- 新增 `README.en.md`、Issue 表单（bug / feature）、`CONTRIBUTING.md`、`CHANGELOG.md`。
- 内部施工计划文档归档到 `docs/internal/`，清理文档中的本机绝对路径。
- 不再跟踪 `xime-site/.wbapp_*.genie` 本地脚手架文件。

## [0.10.0] - 2026-12-20

首个公开版本。

### 新增
- **开源合规**：`LICENSE`（MIT）；`THIRD_PARTY.md` 列明词源、维基统计（CC BY-SA 4.0）、Twemoji（CC BY 4.0）、字体点阵（OFL 1.1）等署名与义务；安装包内携带 `LICENSE` 与 `THIRD_PARTY.md`。
- **分发**：预编译 `.deb` 与 Arch 包、`SHA256SUMS`，进入 GitHub Releases。

### 变更
- **移除 msime 词源**：`msime-dictionary` 无统一开源许可（混合含 GPL-3.0），构建默认不再并入；`XIME_USE_MSIME=1` 时才会读取本地导出（仅供自用构建）。重建全部数据，词条 352,287；`womenyihui` 恢复判为「我们也会」。
- 根 README 重写为面向用户的入口：首屏截图、一句话定位、Release 安装、**卸载与恢复**、许可说明；`xime-rs/README.md` 顶部按 Slint 候选窗现状更新（主线为宿主 gnu 动态链接构建）。
- 仓库更名为 `skyitachi/xime`（旧地址自动重定向），补齐描述与 topics。
- 候选窗 UI 细节调整（配置项、皮肤、设置页）。
- 修复错拼学习中重复原样提交时纠错抑制次数累计（#7）。

### 修复
- 词库重构期间封顶无外语料证据的字频先验，修复部分词频回归。
- 学习：选词学习提频与用户词优先级（已有内置词的用户词不再被静默丢弃），对应 `learning-ranking-plan`。

## [0.8.0] - 2026-12-18

### 新增
- **MSIME 风格候选窗**：候选卡片、预编辑/翻页头、阴影与模式徽标；内置 MSIME 调色板与系统深色检测；零依赖 `skin.toml` 解析与加载；外观设置接入 CLI 与设置页。
- **错拼学习（Typo Learning）**：Y/N/S 反馈、动态调价与抑制；用户学习日志（选词提频 / 个人上下文 / 用户词）与评估器。
- 输入法协议版本检查（PR #5）。

## [0.7.1] - 2026-12-13

### 修复
- 程序名归一化：WPS 组件名统一为 `wps`（`[apps]` 规则此前可能不生效）。
- 接管 `org.freedesktop.portal.Fcitx`，修复 WPS 无法输入中文。

## [0.7.0] - 2026-12-13

### 新增
- 设置页程序选择器：搜索、键盘选中、保存热生效；零依赖 `.desktop` 扫描与程序目录搜索。
- 设置页按键映射（方向键 / 编辑键）与 `Ctrl+1/2/3` 切页。
- 设置保存后异步通知运行中的 xime 重载配置；Wayland、DBus、候选窗三端接入 `ConfigStore` 热重载。

### 修复
- `[apps]` 去重与保存基准修正；清空应用记忆后已打开窗口立即回退。

## [0.6.0] - 2026-12-13

### 新增
- `xime-switch fcitx5` 清理时序与看门狗自退；自持 `org.xime.Focus` 时忽略陈旧偏移文件。
- `xime-im-state` 每键同步改为 500ms 指纹节流。

### 修复
- 高精度配置指纹与 `ConfigStore` 共享配置底座，修复多前端配置不同步。

## [0.5.0] - 2026-12-13

### 重大变更
- **P1 架构重构**：拆分为 `xime-core` / `xime-wl` / `xime` 三包 Cargo Workspace，核心引擎零 Wayland/DBus/Slint 依赖。
- **SharedSlint** 进程级渲染线程，各候选窗统一接入，根治换屏/重连退回 Canvas。
- **`xime --both` 单进程多前端**（Wayland 原生 + fcitx5-DBus），共享解码器、词库与渲染线程；`xime-both` 瘦身为单进程启动器。

## 0.5.0 之前

早期提交（未打标签）依次完成了：Wayland `zwp_input_method_v2` / KWin `zwp_input_method_v1` 原生前端、IBus 前端（`--ibus`）、fcitx5-DBus 前端（XWayland / X11）、三阶 modified Kneser-Ney 语言模型（`mkngram`）、模糊音与拼写容错、35 万词条词库、彩色 emoji 与英文补全、layer-shell 与 X11 候选窗、Slint 候选窗迁移，以及 C 版（`wayland-ime/`，现已冻结）。
