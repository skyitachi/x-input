# xime P1 架构重构计划

> **状态**：已完成（2026-12-13，`xime` v0.5.0；P1-1～P1-4 全部落地并通过真机验收）
> **前置基线**：P0 已完成（`xime` v0.4.0）
> **日期**：2026-12-13

---

## 一、背景与 P0 已完成基线

### 1.1 P0 已落地的重构成果

在进入 P1 之前，P0 已经把单文件、内存放大和状态机漂移的三个最紧迫问题收口：

1. **解码器缓存共享化**：[`xime-rs/src/engine.rs`](../../xime-rs/src/engine.rs) 将 1 MiB `cost_cache`、路径与边工作区抽为进程级 `OnceLock<Mutex<Decoder>>` 单例（同时移除了被旁路的死字段 `ctx_cache`）；每个 `Engine` 实例仅保留输入串、候选列表和 `variant`，`Engine::new()` 初始堆分配降为 0 字节，首次构造成本由 `0.78 ms` 降至 `0.00 ms`。
2. **Wayland 前端接入统一会话状态机 + `main.rs` 拆解**：[`xime-rs/src/session.rs`](../../xime-rs/src/session.rs) 收口 `punct_of`、`page_range` 与 keysym 常量，提供 `key_zh_with`、`key_en_with`、`commit_upper_with`、`commit_current`；Wayland 前端迁入 [`xime-rs/src/wayland.rs`](../../xime-rs/src/wayland.rs)，CLI/探针/微基准迁入 [`xime-rs/src/cli.rs`](../../xime-rs/src/cli.rs)，[`xime-rs/src/main.rs`](../../xime-rs/src/main.rs) 从 3,862 行降至 325 行。
3. **46 MB 数据外置只读 `mmap`**：新增 [`xime-rs/src/data.rs`](../../xime-rs/src/data.rs)，默认通过 `libc::mmap(PROT_READ | MAP_PRIVATE)` 零拷贝映射 `data/*.bin`（支持 `XIME_DATA_DIR`、`<exe>/../share/xime`、`$XDG_DATA_HOME/xime`、`/usr/share/xime` 与开发期源码目录），保留 `--features embed-data` 兼容单文件构建。`target/release/xime` 二进制体积从 **55 MB** 降至 **9.7 MB**。
4. **基线验证通过**：`cargo test --release` 166 项全过，0 warning；`cargo check --features embed-data --tests` 通过；`build-deb.sh`、`build-arch.sh`、`xime-install` 与文档已对齐 P0 布局。

### 1.2 P1 要解决的两大结构性问题

1. **单 crate 编译边界与 Wayland 基础设施重复**：所有代码（词库/解码核心、Wayland wire/SHM、DBus/IBus、Slint UI、CLI 探针）仍在同一个 crate 内编译；同时 `wayland.rs`、`layer_popup.rs`、`settings/window.rs` 各自维护了一套 `Buffer` / `Buf` 与 `wl_shm_pool` 重建逻辑。
2. **双进程模型导致状态文件侧信道化与 Shell Supervisor 脆性**：`packaging/xime-both`（545 行 POSIX sh）同时拉起 `xime` 与 `xime --dbus` 两个进程，导致：
   - 中英切换靠 `xime-im-state` 文件同步（[`xime-rs/src/im_state.rs`](../../xime-rs/src/im_state.rs)）；
   - 焦点窗口偏移因 `org.xime.Focus` 互斥而靠 `xime-focus-window` 文件传递（[`xime-rs/src/app_name.rs`](../../xime-rs/src/app_name.rs)）；
   - 上屏历史 `history.tsv` 靠 `O_APPEND` 追加，但两进程各自持有内存 `HashMap`，Wayland 侧刚打出的新词在 DBus 侧重启前无法享受提频；
   - `Decoder` 热缓存在两个进程间无法互通。

P1 的目标：**拆为 Cargo Workspace 物理隔离核心与外壳 + 引入共享 Slint 渲染线程 + 收敛为 `xime --both` 单进程多前端 + 瘦身 `xime-both` 脚本**。

---

## 二、P1-1：Cargo Workspace 拆分与公共 `xime-wl` / `xime-core` 抽离

### 2.1 目标目录布局

保留 `xime-rs/Cargo.toml` 作为 **Workspace 根与主二进制 package `xime`**，新增两个内部子 crate：

```text
xime-rs/
├── Cargo.toml                 # [workspace] members = [".", "crates/xime-core", "crates/xime-wl"]
│                              # + [package] name = "xime"（保留产物路径 target/release/xime）
├── build.rs                   # 仅主包编译 ui/all.slint
├── data/                      # 构建期生成，运行期默认外置 mmap
├── ui/
├── crates/
│   ├── xime-wl/               # 公共 Wayland 客户端协议与 SHM 缓冲封装（仅依赖 libc）
│   │   ├── Cargo.toml
│   │   └── src/
│   │       ├── lib.rs
│   │       ├── wire.rs        # 原 src/wire.rs（Conn::from_fd 改为 pub）
│   │       ├── proto.rs       # 原 src/proto.rs
│   │       ├── shm.rs         # 原 src/shm.rs
│   │       └── buffer.rs      # 新增 ShmBuffer::ensure / ShmBuffer::destroy
│   └── xime-core/             # 引擎、词库、语言模型、配置、会话状态机（零 Wayland/DBus/Slint）
│       ├── Cargo.toml         # 仅依赖 libc + tiny-skia
│       └── src/
│           ├── lib.rs
│           ├── data.rs        # 外置 mmap + embed-data feature
│           ├── dict.rs
│           ├── ngram.rs
│           ├── fuzzy.rs
│           ├── engine.rs
│           ├── en.rs
│           ├── zh.rs
│           ├── history.rs
│           ├── app_mode.rs
│           ├── im_state.rs
│           ├── keymap.rs
│           ├── font.rs
│           ├── emoji.rs
│           ├── emoji_vec.rs
│           ├── render.rs
│           ├── popup.rs
│           ├── config.rs
│           └── session.rs
└── src/                       # 主包 xime：协议前端（wayland / fcitx_dbus / ibus / app_name / app_hooks）、
                               # UI 外壳（ui_slint / layer_popup / x11_popup / settings/*）、cli、main
```

### 2.2 `xime-wl` 公共封装与重复消除

1. 将 `src/wire.rs`、`src/proto.rs`、`src/shm.rs` 迁入 `crates/xime-wl/src/`，并将 `Conn::from_fd` 从 `pub(crate)` 提升为 `pub`（供测试和外部模块直接构造连接）。
2. 在 `crates/xime-wl/src/buffer.rs` 新增 `ShmBuffer`（替代三处重复的 `Buffer` / `Buf` 与 `wl_shm_pool` 重建逻辑）：
   - `ShmBuffer::ensure(slot: &mut Option<ShmBuffer>, conn: &mut Conn, shm_global: u32, name: &str, w: i32, h: i32) -> io::Result<&mut ShmBuffer>`：尺寸一致时原地复用，变化时先按顺序 `buffer_destroy` + `pool_destroy`，再创建新 `Shm`、`wl_shm_pool` 和 `ARGB8888`（`SHM_FORMAT_ARGB8888 = 0`）`wl_buffer`。
   - `ShmBuffer::destroy(slot: &mut Option<ShmBuffer>, conn: &mut Conn) -> io::Result<()>`。
3. 将以下三处改用 `xime_wl::ShmBuffer`：
   - [`xime-rs/src/wayland.rs`](../../xime-rs/src/wayland.rs)：移除本地 `struct Buffer` 与 `Xime::ensure_buffer`。
   - [`xime-rs/src/layer_popup.rs`](../../xime-rs/src/layer_popup.rs)：移除本地 `struct Buf` 与 `Win::ensure_buffer`。
   - [`xime-rs/src/settings/window.rs`](../../xime-rs/src/settings/window.rs)：移除本地 `struct Buf` 与 `Win::ensure_buffer`。

### 2.3 `xime-core` 迁移要点（可见性与路径）

1. **极简依赖面**：`xime-core` 只依赖 `libc`（`mmap` / `flock` 等）和 `tiny-skia`（矢量 emoji 光栅化），彻底不碰 `zbus`、`x11rb`、`slint`、`fontconfig`、`futures-lite`。`cargo test -p xime-core` 可在不触发 Slint 编译的情况下秒级运行。
2. **Feature 透传**：主包 `xime-rs/Cargo.toml` 保留 `embed-data = ["xime-core/embed-data"]`。
3. **可见性升级**：
   - [`xime-rs/src/session.rs`](../../xime-rs/src/session.rs) 中供 `wayland.rs`、`fcitx_dbus.rs`、`ibus.rs`、`cli.rs` 调用的 `pub(crate)` 类型、字段、常量与函数（如 `Global`、`CtxInner`、`Outcome`、`Snapshot`、`PopupSink`、`handle_key`、`key_zh_with`、`key_en_with`、`commit_upper_with`、`commit_current`、`snapshot`、`snapshot_with`、`toggle_mode`、`eff_chinese`、`ascii_letter`、`punct_of`、`page_range`、`pick`、`IM_EN`、`IM_ZH`、`ST_*`、`KS_*`、`PAGE_SIZE`、`MODE_OSD_MS`、`LAYOUT_HORIZONTAL`）全部升为 `pub`。
   - [`xime-rs/src/config.rs`](../../xime-rs/src/config.rs) 中的 `AppRule::matches`、`Settings::apply` 等由 `pub(crate)` 升为 `pub`。
4. **`data.rs` 路径适配**：
   - `xime-core` 位于 `xime-rs/crates/xime-core/`，因此 `include_bytes!` 在 `embed-data` 模式下需改为 `concat!("../../../data/", $file)`；
   - 非 `embed-data` 模式下开发期回退目录需同时尝试 `PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../data")`（指向 `xime-rs/data`）与 `PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("data")`。

### 2.4 关于 `xime-settings` 是否拆为独立二进制的取舍

- P0 外置 46 MB 数据后，`target/release/xime` 本身已只有 **9.7 MB**；但 Slint 软件渲染运行时 + fontconfig/freetype 胶水仍占约 7 MB。
- 若单独拆出 `xime-settings` 二进制，两个可执行文件都会各自携带 ~7 MB 的 Slint 运行时，磁盘总占用反而增加约 7 MB，且要同步改动 `xime-settings.desktop`、`build-deb.sh`、`build-arch.sh`、`xime-install` 与权限校验。
- 因此 P1 **保持 `xime --settings` 单二进制入口不变**，仅在代码层级通过 Workspace 边界解耦。

---

## 三、P1-2：进程级共享 Slint 渲染线程（单进程多前端的硬前置）

### 3.1 问题根因

当前 [`xime-rs/src/ui_slint.rs`](../../xime-rs/src/ui_slint.rs) 的 `SlintUi::new()` 直接调用全局 `slint::platform::set_platform(...)`：

- `slint::platform::set_platform` 在同一个进程内**只允许成功一次**；
- `MinimalSoftwareWindow` 与 Slint 生成的 `CandidateBar` 内部持有 `Rc`，均为 `!Send`；
- 在现有的双进程模型里，`xime`（Wayland）与 `xime --dbus` 各跑在独立进程中，互不干扰。一旦在 P1-3 合入**单进程多前端**，Wayland 主线程和 `layer_popup` / `x11_popup` 后台线程都会尝试调用 `SlintUi::new()`，后启动的一方必然触发 `set_platform` 失败并静默退回旧版 8bpp Canvas。
- 顺带一提：当前 `layer_popup.rs` 的断线自愈循环里，第二次 `Win::new()` 也会因为进程内已经调用过 `set_platform` 而悄悄退回 Canvas——改成进程级共享渲染线程后该隐患将一并根治。

### 3.2 设计方案：`SharedSlint` 渲染服务线程

在 `src/ui_slint.rs` 中新增进程级单例 `SharedSlint`：

1. **唯一所有权线程**：首次调用 `SharedSlint::get(scale, style)`（`OnceLock<SharedSlint>`）时，拉起一条命名后台线程 `xime-slint-render`，在该线程内调用一次 `SlintUi::new(scale, style)` 并永久持有该 `!Send` 的 `SlintUi` 实例。
2. **同步 RPC 协议**（`std::sync::mpsc`）：
   - `Render { cands: Vec<String>, has_prev: bool, has_next: bool, scale: f32, style: Option<Style>, reply: Sender<(i32, i32, Vec<u32>)> }`
   - `RenderOsd { label: String, scale: f32, style: Option<Style>, reply: Sender<(i32, i32, Vec<u32>)> }`
   - `Reload { style: Style, reply: Sender<()> }`
   - `SetScale { scale: f32, reply: Sender<()> }`
   - 渲染线程仅在 `scale` 或 `style` 发生变化时才触发 `set_scale` / `reload`，避免无谓重算。
3. **调用方统一改造**：
   - `wayland.rs`、`layer_popup.rs`、`x11_popup.rs` 均改持轻量句柄 `SharedSlint`（或通过 `SharedSlint::try_get(...)`），不再各自持有 `SlintUi` 或直接调用 `set_platform`。
   - 注意点：`layer_popup` 和 `x11_popup` 在同一进程与 Wayland 前端并存时，若各自调用 `Render` 带入各自的 `scale` 与 `style`（例如 Wayland 侧在 1.5x fractional scale 屏、XWayland 在 1x output 屏），请求自带目标 `scale` 可确保互不踩踏。
4. **离线探针兼容**：保留 `SlintUi` 原结构供 `cli.rs` 中的 `--ui-probe`、`--osd-probe` 以及单元测试直用。

---

## 四、P1-3：单进程多前端（`xime --both`）与状态收口

### 4.1 启动模式与线程模型

在 `src/main.rs` 新增 `--both` 运行模式，同时**完整保留**既有单前端入口以确保向后兼容：

- `xime`（默认）：仅 Wayland 前端
- `xime --dbus`：仅 fcitx5 DBus 前端（X11 / 纯 DBus 场景）
- `xime --ibus`：仅 IBus 引擎前端（GNOME）
- `xime --both`：**单进程同时运行 Wayland 前端 + fcitx5 DBus 前端 + Focus 推送服务**

`--both` 内部架构：

```text
xime --both（单进程）
 ├── 共享 Arc<Global>（chinese / variant / active_override / popup）
 ├── 共享 Decoder（OnceLock<Mutex<Decoder>>）
 ├── 共享 history::Store（OnceLock<RwLock<Store>>）
 ├── 共享 app_name Focus 缓存（org.xime.Focus + win_pos）
 ├── 共享 SharedSlint（xime-slint-render 线程）
 │
 ├── 线程 1（主线程）：Wayland 前端（Xime::run，zwp_input_method_v1 / v2）
 ├── 线程 2：app_name Focus D-Bus 服务（org.xime.Focus）
 └── 线程 3：fcitx5 DBus 前端（fcitx_dbus::spawn_in_process，org.fcitx.Fcitx5）
              └── 内部按需拉起 layer_popup / x11_popup 候选窗线程
```

### 4.2 内存状态统一与文件侧信道降级

1. **中英态与简繁态直接走 `Arc<Global>`**：
   - `wayland::Xime` 持有 `Arc<Global>`，不再独自维护孤立的 `self.chinese` / `self.variant` 副本；
   - `Global::toggle()` / `Global::set_im()` / `Global::toggle_variant()` 内存即时生效（仍顺带调用 `im_state::write`，以便用户手动并行运行独立 `--dbus` 或 `--ibus` 时仍能同步）。
2. **`history` 即时互通**：由于同一进程共用 `OnceLock<RwLock<Store>>`，在 Wayland 应用（如 Chrome/foot）里刚选过的词，切到 XWayland 应用（如微信/WPS）时下一秒即可享受历史提频。
3. **`app_name` 偏移与焦点名内存共享**：[`xime-rs/src/app_name.rs`](../../xime-rs/src/app_name.rs) 的 `FocusService` 与 `wayland` / `fcitx_dbus` 同进程运行，内存 `Cache.win_pos` 与 `Cache.pushed` 直接共享，不再依赖 `xime-focus-window` 临时文件中转（`publish_offset` 仍可保留作为兼容兜底，或仅在单前端进程时读取）。
4. **`Decoder` 跨前端共用**：Wayland 与 DBus 共用同一份 1 MiB `cost_cache`，避免跨窗口冷启动。

### 4.3 失败隔离与降级边界（严禁互相连坐）

单进程的最大风险是「一条前端出错把整进程拖死」，因此必须在线程边界明确隔离规则：

1. **DBus 服务名被占用时**：`fcitx_dbus::spawn_in_process` 启动时若发现 `org.fcitx.Fcitx5` 已被真 `fcitx5` 占用，仅打印日志并结束 DBus 线程，**Wayland 前端继续正常工作**。
2. **DBus 运行中丢失服务名时**：[`xime-rs/src/fcitx_dbus.rs`](../../xime-rs/src/fcitx_dbus.rs) 原第 882-885 行在 `args.name() == svc` 且失去 owner 时会直接调用 `std::process::exit(3)`。在 `--both` 同进程模式下**禁止直接 `std::process::exit(3)`**——改为打印日志并退出 DBus 线程（或退避后重连，取决于是否由外部系统激活），防止误杀正常工作的 Wayland 前端。仅独立 `--dbus` 模式保留 `exit(3)`。
3. **无 Wayland 席位或纯 X11 / GNOME 会话下运行 `xime --both`**：
   - 若环境变量无 `WAYLAND_DISPLAY` / `WAYLAND_SOCKET`，或 `XDG_CURRENT_DESKTOP` 为 GNOME，则跳过 Wayland 前端初始化，主线程直接运行（或阻塞等待）DBus 前端退出；
   - 若 Wayland 连接失败或 `no_seat == true`（席位被占用 / 合成器无协议），但同进程 DBus 线程已成功接管 `org.fcitx.Fcitx5`，则主线程释放单实例锁或转入等待 DBus 线程，**不终止 DBus 对 X11/XWayland 应用的服务**。
4. **单实例锁语义**：`--both` 仍持有 `single_instance::try_lock()` 避免重复拉起 Wayland 前端；当 Wayland 前端退出且进程退化为纯 DBus 守护时，释放 `xime.lock`（通过可显式 `drop` 的 `LockGuard`），以免挡住随后由 KWin 拉起的新 Wayland 实例。

---

## 五、P1-4：瘦身 `packaging/xime-both` 与周边脚本兼容

### 5.1 `packaging/xime-both` 瘦身方向

当前 [`xime-rs/packaging/xime-both`](../../xime-rs/packaging/xime-both) 共 545 行，核心负担集中在：`start_dbus`、`supervise_dbus`、`find_dbus_pid`、`find_wayland_pid`、`cleanup` 信号回收与父子 PID 文件协调。

单进程化后，改写为以下清晰流程（预计压到 ~150 行以内）：

1. **参数保留**：继续支持无参、`--dbus-only`、`--status`、`-h/--help`，对外 CLI 契约零破坏。
2. **`--dbus-only` 或 X11/GNOME 会话**：注册用户级 `org.fcitx.Fcitx5.service` 后直接 `exec "$XIME" --dbus`。
3. **正常 Wayland 会话（wlroots 系，或由 KWin 传入 `WAYLAND_SOCKET` 直接拉起时）**：
   - 先调用 `ensure_dbus_service` 注册用户级 D-Bus 服务文件（压过系统 `/usr/share/dbus-1/services/org.fcitx.Fcitx5.service`，Exec 指向 `"$XIME" --dbus` 或 `xime-both --dbus-only`）；
   - 直接 `exec "$XIME" --both "$@"`。由 `systemd`（`Restart=always`）或 KWin 负责进程生命周期，不再在 shell 里维护两套子进程监控和退避重启循环。
4. **KDE 无 `WAYLAND_SOCKET` 兜底路径保留**：
   - 当外部（如 `xime.service` 或用户终端）直接调用 `xime-both`，当前处于 KDE 且 `kwinrc` 已配置 `xime.desktop`、且未传入 `WAYLAND_SOCKET` 时：
   - 仍通过 `ensure_kwin_im` + `start_kwin_seat_watchdog` 触发 KWin 拉起 `xime.desktop`（`Exec=/usr/bin/xime-both`，由 KWin 注入 `WAYLAND_SOCKET` 后就会走上面的 `exec "$XIME" --both` 分支，同时持有 Wayland 与 DBus）。
5. **`--status` 兼容展示**：同时识别单进程 `--both`（cmdline 含 `--both` 的 `xime` 进程同时标记 Wayland 与 DBus 前端运行中）与传统双进程形态。

### 5.2 关联脚本与配置排查清单

1. [`xime-rs/packaging/xime-reconnect-shell`](../../xime-rs/packaging/xime-reconnect-shell)：第 39 行找 DBus 前端 PID 时从 `grep -q -- '--dbus'` 改为匹配 `--dbus` 或 `--both`，确保 `xime.service` 重启后 Quickshell 重连判定继续准确。
2. [`xime-rs/packaging/xime-switch`](../../xime-rs/packaging/xime-switch)：核对 `stop_xime()` 中对 `xime`、`xime-both`、`$XDG_RUNTIME_DIR/xime-both.pid` 与用户级 `org.fcitx.Fcitx5.service` 的清理逻辑是否覆盖单进程 `--both`（目前 `pkill -x xime` 已能命中，需确认不残留锁或孤儿）。
3. [`xime-rs/packaging/xime.service`](../../xime-rs/packaging/xime.service) 与 [`xime-rs/packaging/xime.desktop`](../../xime-rs/packaging/xime.desktop)：`Exec=/usr/bin/xime-both` 无需变更路径，只需更新注释。
4. [`xime-rs/packaging/xime-compat`](../../xime-rs/packaging/xime-compat)：核对其中对 `xime-both` 与 `--dbus-only` 的探测逻辑。

---

## 六、分阶段实施顺序与验收标准

建议按 **5 个独立可编译/可测试的阶段** 顺序推进（前 3 步先建 Workspace 骨架；Workspace 建好后，后续子包改造可按模块并行或独立验证）：

| 阶段 | 范围 | 验收标准 |
|---|---|---|
| **Phase 1：`xime-wl` 抽离** | 新建 `crates/xime-wl`（`wire`、`proto`、`shm`、`buffer`），替换 `wayland.rs`、`layer_popup.rs`、`settings/window.rs` 三处重复 SHM 缓冲 | `cargo test --workspace` 全过，0 warning；`xime-wl` 仅依赖 `libc` |
| **Phase 2：`xime-core` 抽离** | 新建 `crates/xime-core`（18 个核心模块），调整可见性与 `data.rs` 回退路径；主包透传 `embed-data` | `cargo test -p xime-core` 独立秒级通过；`cargo test --workspace` 与 `cargo check --features embed-data --tests` 全过 |
| **Phase 3：`SharedSlint` 共享渲染线程** | 在 `ui_slint.rs` 引入 `SharedSlint` 服务线程，替换 `wayland.rs` / `layer_popup.rs` / `x11_popup.rs` 对 `SlintUi::new()` 的直接调用 | `cargo test --workspace` 全过；`--ui-probe` / `--osd-probe` 正常写 BMP；`layer_popup` 重连不再退回 Canvas |
| **Phase 4：`xime --both` 单进程多前端** | 实现 `fcitx_dbus::spawn_in_process`、共享 `Arc<Global>` / `history` / `app_name` / `Decoder`、降级与锁释放逻辑 | `--both` 启动同时持有 `zwp_input_method` 与 `org.fcitx.Fcitx5`；Wayland 与 DBus 切中英/简繁/历史词实时同步；占用 DBus 服务名时不误杀 Wayland |
| **Phase 5：脚本瘦身、打包与文档** | 瘦身 `packaging/xime-both`，更新 `xime-reconnect-shell` / `xime-switch` 兼容性，更新 `README.md` 与 `xime-rs/README.md` | `sh -n packaging/*` 全过；`./build.sh` 产出 deb / Arch 包且二进制保持 ~10 MB 量级；`xime-both --status`、`--query`、`--bench`、`--check` 全通 |

### 统一回归命令清单

```sh
cd xime-rs
cargo test --workspace --release
cargo test -p xime-core
cargo test -p xime-wl
cargo check --features embed-data --tests
cargo build --release
ls -lh target/release/xime
./target/release/xime --query nihao
./target/release/xime --bench
./target/release/xime --ui-probe /tmp/xime-ui.bmp nihao
sh -n packaging/xime-both packaging/xime-reconnect-shell packaging/xime-switch packaging/xime-setup
```

---

## 七、风险点与对策

| 风险 | 影响 | 对策 |
|---|---|---|
| **Slint `set_platform` 单次限制与线程亲和性** | 多前端或 `layer_popup` 重建时第二个 `SlintUi::new` 静默失败退回 Canvas | Phase 3 强制收口到唯一的 `xime-slint-render` 线程，所有线程发消息请求像素，彻底不跨线程共享 Slint 对象 |
| **KDE 下 `WAYLAND_SOCKET` 席位与锁争用** | KWin 拉起 `xime --both` 前若有非 KWin 进程抢先占住 `xime.lock`，KWin 拉起的进程会退出 | `xime-both` 保留无 `WAYLAND_SOCKET` 时的 `kde_im_entry_is_xime` 检查，不直接拉 Wayland 前端；同时纯 DBus 降级时释放 `xime.lock` |
| **同进程下双前端中英切换提示（OSD）冲突** | Wayland 与 DBus 同时持有一份 `Global`，若逻辑不清可能导致 OSD 弹错屏幕或重复收回 | Wayland 前端自己画 `input_popup_surface` 的 OSD，DBus 前端通过 `Global::flash_mode` 走 `PopupSink`，互不抢各自表面；只在真正触发按键的那个前端上弹 OSD |
| **单进程内存共享下的锁粒度** | 若 `Decoder` 或 `Global` 持有锁期间执行耗时 I/O（如 D-Bus await），会阻塞另一前端按键 | 严格保持 `session.rs` 约定：**锁内只做纯内存计算，D-Bus 信号发送、Wayland socket 写与 `history` 压缩一律在锁外执行** |
| **外部脚本 grep `--dbus` 失效** | `xime-reconnect-shell`、`xime-both --status` 找不到单进程 `--both` | Phase 5 统一审计所有 `packaging/` 下匹配 `--dbus` 的脚本并同步适配 |
