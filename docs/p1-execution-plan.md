# xime P1 可执行任务计划

> **目标读者**：执行者（Claude Code）
> **设计依据**：[`docs/p1-architecture-plan.md`](./p1-architecture-plan.md)（架构设计）与 [`.workbuddy/memory/MEMORY.md`](../.workbuddy/memory/MEMORY.md)（长期约定与验证纪律）
> **状态**：已完成（2026-12-13，`xime` v0.5.0）
> **总任务数**：21 个原子任务（Phase 1: 4 / Phase 2: 4 / Phase 3: 4 / Phase 4: 5 / Phase 5: 4）
>
> **执行结果**：21 项全部完成并分阶段提交（tag `p0-baseline` / `p1-phase1` / `p1-phase2` /
> `p1-phase3` / `p1-phase4`）。`cargo test --workspace --release` 177 项通过；
> 真机 KDE 验证单进程 `xime --both` 同时持有 Wayland 席位、`org.fcitx.Fcitx5` 与
> `org.xime.Focus`，Wayland 与 XWayland 两条路径均实测打出「你好」，切换提示只弹一次。

---

## 零、执行前检查清单（Phase 1 之前必须逐项确认）

开始任何代码修改前，先在仓库根目录 `/home/skyitachi/lab/x-input` 与 `xime-rs/` 完成以下基线核对：

- [ ] **1. 确认 P0 基线提交与工作区干净，并打回滚标签**
  - 当前 `HEAD` 已处于 P0 提交 `3196472`（`refactor: P0 架构收口（解码器共享 / main 拆分 / 数据外置 mmap）`）。
  - 执行 `git status -sb` 确认除规划文档外无未提交的源码改动，并打本地基线标签 `git tag p0-baseline 3196472`（或当前干净 HEAD），确保 P1 任意阶段失败都能一键回退到 P0。
- [ ] **2. 跑通 P0 测试基线**
  - 在 `xime-rs/` 执行：`cargo test --release`（预期 166 项全过，0 warning）与 `cargo check --features embed-data --tests`（预期通过）。
- [ ] **3. 确认外置数据目录完好**
  - 确认 `xime-rs/data/` 含 `dict.bin`、`en.bin`、`zh.bin`、`atlas.bin`、`emoji.bin`、`emoji-keys.bin`、`emoji-vs16.bin`、`emoji-vec.bin`（及可选 `ngram.bin`、`val_map.bin`），总计 ~46 MB。
- [ ] **4. 确认本机打包与 GUI 验证工具可用（Phase 3–5 验收用）**
  - 确认 `~/.local/bin/xime-unit-run`、`/run/user/1000/.ydotool_socket` + `ydotool`、`spectacle`、`convert`（ImageMagick）、`~/.local/share/konsole/xime-keytest.profile` 存在；`busctl`、`flock`、`sh` 可用。
  - 严守验证纪律：**所有 GUI 进程必须通过 `xime-unit-run` 启动**（沙箱 `/dev/shm` 与宿主隔离，直接启动 GUI 会静默无画面）；**按键注入用键盘通道**（`YDOTOOL_SOCKET=/run/user/1000/.ydotool_socket ydotool` 或 `xime-keytest`，不要依赖不可靠的指针坐标点击）。
- [ ] **5. 确认编码与冻结约束**
  - 新增函数名、测试函数名一律使用 **英文 `snake_case`**（注释与断言文本可用中文）。
  - C 版目录 `wayland-ime/` **已冻结**，P1 全程禁止修改。

---

## 一、架构文档与现实源码不符清单（执行必读修正）

以下是在抽查实际源码后发现的与 [`docs/p1-architecture-plan.md`](./p1-architecture-plan.md) 不一致或未提及的关键事实，执行时**以本清单修正后的方案为准**：

| # | 架构文档描述 / 假设 | 实际源码现状 | 修正方案（落点任务） |
|---|---|---|---|
| 1 | §2.1 / §2.3 将 `app_mode.rs`、`config.rs` 迁入 `xime-core`，`app_name.rs` 留在主包 | [`xime-rs/src/app_mode.rs`](../xime-rs/src/app_mode.rs) L35 与 [`xime-rs/src/config.rs`](../xime-rs/src/config.rs) L448 均调用 `crate::app_name::normalize(program)`，而 `app_name.rs` 依赖 `zbus` / `futures-lite` / `x11rb` | 将纯字符串函数 `normalize(raw: &str) -> String` 下沉至 `xime_core::app_mode::normalize`，`config.rs` 改调 `crate::app_mode::normalize`，主包 `src/app_name.rs` 改为 `pub use xime_core::app_mode::normalize;`（**T2.1**） |
| 2 | §2.2 第 3 条称 `settings/window.rs` 要移除 `Win::ensure_buffer` | [`xime-rs/src/settings/window.rs`](../xime-rs/src/settings/window.rs) L633 实际方法名为 **`Win::ensure_buf`**（调用点在 L688）；且 L650-651 留有一段与 L701-705 矛盾的旧注释 | 移除 `Win::ensure_buf` 与本地 `struct Buf`（L78-84），改用 `xime_wl::ShmBuffer::ensure`，保留 `XIME_SETTINGS_DIAG` 下的 `[diag] buffer 重建` 日志并清理过时注释（**T1.4**） |
| 3 | §3.2 要求 `SharedSlint` 仅在 `scale` 或 `style` 变化时才触发 `set_scale` / `reload` | [`xime-rs/src/popup.rs`](../xime-rs/src/popup.rs) L50 的 `Style` 仅派生了 `#[derive(Clone)]`，**未实现 `PartialEq` / `Eq`**（其内部 `Layout` / `Theme` / `Colors` / `Metrics` 均已实现） | 给 `popup::Style` 补 `#[derive(Clone, Debug, PartialEq, Eq)]`（**T2.1**） |
| 4 | §3.1 仅指出 `layer_popup.rs` 断线自愈 `Win::new()` 会二次触发 `set_platform` | [`xime-rs/src/layer_popup.rs`](../xime-rs/src/layer_popup.rs) L633-637 在多屏 `scale` 变化时也直接调了 `self.ui = SlintUi::new(scale as f32, &self.style)`，同样必撞 `set_platform` 并静默退回 Canvas | Phase 3 接入 `SharedSlint` 后删除 L633-637 的重建逻辑，改为渲染请求直接传 `scale as f32`，两处隐患一并根治（**T3.3**） |
| 5 | §3.2 未提及单测中 `set_platform` 冲突风险 | [`xime-rs/src/settings/view_slint.rs`](../xime-rs/src/settings/view_slint.rs) L580、L711 两个单测会在 `xime` 测试进程内调用 `install_platform()` -> `slint::platform::set_platform(...)`；若在 `ui_slint.rs` 内新增调用真实 `SharedSlint::get()` 的 `#[test]`，并行跑测试必与设置页单测冲突 | `SharedSlint` 渲染线程抽为泛型内部 worker（可注入 mock 后端），单元测试只测 mock worker 的 RPC/去重/并发逻辑，**严禁在主包 `#[test]` 中调真实 `SharedSlint::get()`**；真实渲染由 `--ui-probe`/`--osd-probe`/真机验证覆盖（**T3.1**） |
| 6 | §3.2 RPC 列出了独立的 `SetScale` / `Reload` 与 `Render` 消息 | 多前端并发发 `SetScale(1.5)` + `Render` 与 `SetScale(1.0)` + `Render` 会在通道里交错竞态（A 设完 1.5 被 B 改成 1.0 后 A 再渲染） | `Render` / `RenderOsd` 单条消息原子携带本次调用方所需的 `scale: f32` 与 `style: Style`，渲染线程在单次请求处理内按需比对并切换 `scale`/`style` 后立即渲染，彻底消除交错竞态（**T3.1**） |
| 7 | §4.3 第 4 条要求引入可 `drop` 的 `LockGuard` 释放 `xime.lock` | [`xime-rs/src/single_instance.rs`](../xime-rs/src/single_instance.rs) L12-25 的 `enum Lock` 无 `Drop`，`try_lock()` 写成 `!matches!(acquire(), Lock::Busy)` 靠故意泄漏 fd 保锁；若直接给 `Lock` 加 `Drop`，`try_lock()` 会立即解锁 | 保留 `enum Lock` 不变（不加 `Drop`），新增独立 RAII `pub struct LockGuard(Option<RawFd>)` + `pub fn try_lock_guard() -> Option<LockGuard>`（**T4.1**） |
| 8 | §4.2 移除 `wayland::Xime` 的 `chinese` / `variant` 改为持有 `Arc<Global>` | [`xime-rs/src/wayland.rs`](../xime-rs/src/wayland.rs) L1665-1746 的 `make_test_xime()` 手动填充所有字段，且 L2022/2058/2093 直接写 `x.chinese = ...`；而 `Global::new()` 会读宿主 `$XDG_RUNTIME_DIR/xime-im-state`，直接复用会污染单测 | 为 `Global` 增加 `Global::with_initial(chinese, variant, verbose, tag)`，单测与 `--en` 启动路径通过它初始化，不读也不写宿主 `xime-im-state`（**T4.1 / T4.2**） |
| 9 | §5.1 第 4 条保留 KDE 无 `WAYLAND_SOCKET` 时由 KWin 拉起 `xime.desktop` | 现行 [`xime-rs/packaging/xime-both`](../xime-rs/packaging/xime-both) L488 在进入 `kde_im_entry_is_xime`（L497）**之前**就调用了 `start_dbus`；若照旧先抢 `org.fcitx.Fcitx5`，KWin 拉起的 `xime --both` 将拿不到 DBus 名而退化回双进程 | KDE 无 `WAYLAND_SOCKET` 分支必须**先** `ensure_dbus_service` + `ensure_kwin_im` 让 KWin 拉起 `xime --both` 同进程持双前端，`xime.service` 仅驻留席位看门狗（**绝不抢先起 `--dbus`**）；仅当 KWin 未能拉起且服务名仍空时才兜底（**T5.1**） |
| 10 | §6 仅在回归命令写了 `cargo test --workspace --release`，未提及改 `build.sh` | [`xime-rs/build.sh`](../xime-rs/build.sh) L71 仍是 `cargo test --release`；拆成 Workspace 后不加 `--workspace` 会静默跳过 `xime-wl` 与 `xime-core` 全部单测 | 将 `xime-rs/build.sh` L71 更新为 `cargo test --workspace --release`（**T5.3**；若按 PR 切片，应在 Phase 1/2 合入时提前修改） |
| 11 | §2.1 添加 `[workspace]` 到 `xime-rs/Cargo.toml`，未提版本脚本解析规则 | `build.sh:46`、`build-deb.sh:27`、`build-arch.sh:33`、`scripts/bump-version.sh:46` 全部用 `sed -n 's/^version = "\([^"]*\)"/\1/p' Cargo.toml \| head -n1` 读主包版本 | `[workspace]` 块中**不得**定义带 `version =` 的 `[workspace.package]`，仅放 `members` 与 `resolver = "2"`，主包 `[package]` 的 `version = "0.4.0"` 保持为文件内第一个 `version =`（**T1.1**） |
| 12 | §5.2 未列出 `cli.rs::usage()` 过时文案 | [`xime-rs/src/cli.rs`](../xime-rs/src/cli.rs) L53-55 仍称 `--dbus` 与 Wayland 互斥、未列 `--both`；L80 仍称「Wayland/IBus 链路拿不到程序名」 | 在 **T4.4** 一并补充 `--both` 帮助并修正两处过时文案 |

---

## 二、并行 / 串行依赖图

```mermaid
flowchart TD
    PRE["执行前检查（提交 P0 基线 + 跑通基线测试）"]

    subgraph P1["Phase 1: xime-wl 抽离"]
        T11["T1.1 Workspace + 迁移 wire/proto/shm"]
        T12["T1.2 实现 xime_wl::ShmBuffer + 单测"]
        T13["T1.3 wayland.rs + layer_popup.rs 切 ShmBuffer"]
        T14["T1.4 settings/window.rs 切 ShmBuffer"]
        T11 --> T12
        T12 --> T13
        T12 --> T14
    end

    subgraph P2["Phase 2: xime-core 抽离"]
        T21["T2.1 下沉 app_mode::normalize + Style 补 Eq"]
        T22["T2.2 提升 session.rs / config.rs 可见性"]
        T23["T2.3 创建 crates/xime-core 迁入 18 模块 + data.rs 适配"]
        T24["T2.4 清理主包依赖 + 校验依赖树与 embed-data"]
        T21 --> T23
        T22 --> T23
        T23 --> T24
    end

    subgraph P3["Phase 3: SharedSlint 渲染线程"]
        T31["T3.1 实现 SharedSlint + mock worker 单测"]
        T32["T3.2 wayland.rs 切 SharedSlint"]
        T33["T3.3 layer_popup.rs 切 SharedSlint（修换屏/重连）"]
        T34["T3.4 x11_popup.rs 切 SharedSlint"]
        T31 --> T32
        T31 --> T33
        T31 --> T34
    end

    subgraph P4["Phase 4: xime --both 单进程多前端"]
        T41["T4.1 LockGuard + Global::with_initial/sync"]
        T42["T4.2 wayland::Xime 改持 Arc Global"]
        T43["T4.3 fcitx_dbus::spawn_in_process + 失败隔离"]
        T44["T4.4 main.rs --both 入口 + 降级/锁释放 + cli.rs"]
        T45["T4.5 单进程跨前端共享单测"]
        T41 --> T42
        T41 --> T43
        T42 --> T44
        T43 --> T44
        T44 --> T45
    end

    subgraph P5["Phase 5: 脚本瘦身、打包与文档"]
        T51["T5.1 瘦身 packaging/xime-both"]
        T52["T5.2 适配 reconnect-shell/switch/service/desktop/compat"]
        T53["T5.3 build.sh 切 --workspace + 验证打包"]
        T54["T5.4 更新 README + 全链路与真机截图验收"]
        T51 --> T53
        T52 --> T53
        T53 --> T54
    end

    PRE --> T11
    T13 --> T21
    T14 --> T21
    T13 --> T22
    T14 --> T22
    T24 --> T31
    T32 --> T41
    T33 --> T41
    T34 --> T41
    T45 --> T51
    T45 --> T52
```

**可并行组总结**：
- **组 A（Phase 1 内）**：`T1.3`（`wayland.rs` + `layer_popup.rs`）与 `T1.4`（`settings/window.rs`）文件完全不相交，可并行。
- **组 B（Phase 2 内）**：`T2.1`（`app_mode.rs`/`app_name.rs`/`config.rs`/`popup.rs`）与 `T2.2`（`session.rs`）基本不相交（仅 `config.rs` 有一处重叠，顺序合入或先合 T2.1）。
- **组 C（Phase 3 内）**：`T3.2`（`wayland.rs`）、`T3.3`（`layer_popup.rs`）、`T3.4`（`x11_popup.rs`）完全不相交，可在 `T3.1` 后三路并行。
- **组 D（Phase 4 内）**：`T4.2`（`wayland.rs`）与 `T4.3`（`fcitx_dbus.rs`）完全不相交，可在 `T4.1` 后并行。
- **组 E（Phase 5 内）**：`T5.1`（`packaging/xime-both`）与 `T5.2`（其余 `packaging/*`）文件不相交，可并行。

**强串行约束**：
- `Phase 1 → Phase 2`：确保 Workspace 骨架与 `Cargo.toml` 稳定后再抽大包 `xime-core`。
- `Phase 2 → Phase 3`：`T3.1` 依赖 `popup::Style: PartialEq + Eq` 与稳定模块边界。
- `Phase 3 → Phase 4`：**硬前置**，`--both` 同进程启动 Wayland 与 `layer_popup`/`x11_popup` 前必须先消除多次 `slint::platform::set_platform`。
- `Phase 4 → Phase 5`：`xime-both` 切换 `exec "$XIME" --both` 前必须保证 `--both` 已完成单测与降级验证。

---

## 三、最小可合并切片（推荐 PR / 阶段合入策略）

若不想一次性积压 21 个提交，可按以下 **5 个独立可合并切片** 逐步合入 `master`，每一片都能独立通过 CI / 本机回归且零破坏：

| 切片 | 涵盖任务 | 独立上线价值 | 对用户默认行为影响 | 切片注意事项 |
|---|---|---|---|---|
| **Slice 1（PR 1）** | `T1.1–T1.4`（+ 可提前带 `build.sh` 改为 `--workspace`） | 落地 Workspace 骨架，消除 3 处重复 SHM 缓冲代码 | 无（纯重构） | 务必同时把 `build.sh:71` 改为 `cargo test --workspace --release`，避免后续构建漏跑 `xime-wl` 测试 |
| **Slice 2（PR 2）** | `T2.1–T2.4` | 物理隔离核心引擎与 GUI/DBus，获得秒级 `cargo test -p xime-core` | 无（纯重构） | 合入前必须过 `--features embed-data --tests` 检查 |
| **Slice 3（PR 3）** | `T3.1–T3.4` | **独立修掉两个真实 bug**：`layer_popup` 断线自愈与换屏改 scale 静默退回 Canvas | 仅修复退化，对外接口不变 | 合入前需做一次真机候选窗截图验收（Wayland + DBus 侧） |
| **Slice 4（PR 4）** | `T4.1–T4.5` | 引入 `xime --both` 单进程多前端，供灰度实测；既有 `xime-both` 脚本仍跑双进程兜底 | 无（新 flag opt-in） | 可在本机手动 `xime-unit-run` 跑 `xime --both` 做完整按键+截图验收，无回归后再切默认 |
| **Slice 5（PR 5）** | `T5.1–T5.4` | 正式将 `xime-both` 切换为单进程 `--both`，脚本从 545 行瘦身到 ~150 行，更新打包与文档 | **切换默认运行形态**（对外 CLI 不变） | 合入前在 KDE（无 `WAYLAND_SOCKET` + KWin 拉起）与普通 Wayland/X11 路径完成全量验收；**执行时确认**是否同步 `--bump-minor` 发布 `0.5.0` |

---

## 四、分阶段详细执行计划

---

### Phase 1：`xime-wl` 抽离与 SHM 缓冲统一

#### 1. 前置条件与依赖
- 完成「执行前检查清单」全部 5 项（特别是 P0 提交与 `p0-baseline` 标签）。
- 无其它 Phase 依赖。

#### 2. 原子任务清单

##### T1.1：搭建 Cargo Workspace 并迁出 `wire` / `proto` / `shm` 至 `crates/xime-wl`
- **目标**：建立 Workspace 边界，将纯 Wayland wire/proto/shm 迁入独立子 crate `xime-wl`（仅依赖 `libc`），保持主包所有调用点一次编译通过。
- **新建/修改文件**：
  - 新建 `xime-rs/crates/xime-wl/Cargo.toml`
  - 新建 `xime-rs/crates/xime-wl/src/lib.rs`
  - 移动 `xime-rs/src/{wire.rs,proto.rs,shm.rs}` → `xime-rs/crates/xime-wl/src/{wire.rs,proto.rs,shm.rs}`
  - 修改 `xime-rs/Cargo.toml`
  - 修改 `xime-rs/src/main.rs`
- **关键函数 / 类型**：
  - `xime_wl::wire::{Conn, Incoming, Msg, Args, DISPLAY_ID, inherited_socket_str}`
  - `xime_wl::proto::*`
  - `xime_wl::shm::Shm`
- **可见性调整**：
  - `crates/xime-wl/src/wire.rs` 中 `Conn::from_fd(fd: RawFd) -> Conn`（原 L186）由 `pub(crate)` 提升为 **`pub`**（供 `wayland.rs` 单元测试的 `socketpair` 构造连接）。
  - `crates/xime-wl/src/lib.rs` 导出：`pub mod proto; pub mod shm; pub mod wire;`。
- **迁移注意事项**：
  - `xime-rs/Cargo.toml` 添加：
    ```toml
    [workspace]
    members = [".", "crates/xime-wl"]
    resolver = "2"
    ```
    **切勿**添加带 `version =` 的 `[workspace.package]`，防止破坏 `build.sh` / `bump-version.sh` / `build-deb.sh` / `build-arch.sh` 的 `sed ... | head -n1` 版本读取。
  - `crates/xime-wl/Cargo.toml` 的 `[dependencies]` 仅放 `libc = "0.2"`；`edition = "2021"`。
  - `xime-rs/Cargo.toml` 的 `[dependencies]` 增加 `xime-wl = { path = "crates/xime-wl" }`。
  - `xime-rs/src/main.rs` 移除 `mod proto; mod shm; mod wire;`，改为 `pub(crate) use xime_wl::{proto, shm, wire};`——这样 `wayland.rs`、`layer_popup.rs`、`settings/window.rs`、`cli.rs` 内现有的 `crate::wire` / `crate::proto` / `crate::shm` 无需大面积改动即可直接编译。
  - 保留 `wire.rs` 里的全部 4 个单元测试（含 `sendmsg_fds_writes_whole_message_when_socket_backs_up`），它们会随文件自动归入 `xime-wl` 测试集。

##### T1.2：在 `crates/xime-wl/src/buffer.rs` 新增 `ShmBuffer` 及协议级单元测试
- **目标**：抽离公共 `wl_shm_pool` + `wl_buffer` 生命周期管理，替代 3 处重复实现。
- **新建/修改文件**：
  - 新建 `xime-rs/crates/xime-wl/src/buffer.rs`
  - 修改 `xime-rs/crates/xime-wl/src/lib.rs`（导出 `pub mod buffer; pub use buffer::{ShmBuffer, SHM_FORMAT_ARGB8888};`）
- **关键函数 / 类型**：
  - `pub const SHM_FORMAT_ARGB8888: u32 = 0;`
  - `pub struct ShmBuffer { pub shm: Shm, pub pool: u32, pub buffer: u32, pub w: i32, pub h: i32 }`
  - `pub fn ShmBuffer::ensure<'a>(slot: &'a mut Option<ShmBuffer>, conn: &mut Conn, shm_global: u32, name: &str, w: i32, h: i32) -> io::Result<&'a mut ShmBuffer>`
  - `pub fn ShmBuffer::destroy(slot: &mut Option<ShmBuffer>, conn: &mut Conn) -> io::Result<()>`
- **迁移注意事项**：
  - 尺寸一致（`b.w == w && b.h == h`）时原地复用，**不**发任何 Wayland 请求。
  - 尺寸变化时先 `slot.take()`，严格按顺序调用 `proto::buffer_destroy(conn, b.buffer)` 再 `proto::pool_destroy(conn, b.pool)`（注意：`wayland.rs` 原实现 `?` 传播错误，`layer_popup.rs` / `settings/window.rs` 忽略旧对象销毁错误；建议 `destroy` 传播 `io::Result<()>`，确保连接已断时上层能及时感知而非继续发包）。
  - 校验 `w > 0 && h > 0`（使用 `checked_mul` 防溢出，返回 `InvalidInput`）。
  - 编写英文 `snake_case` 单元测试（基于 `libc::socketpair` + `Conn::from_fd` 对端收包验证）：
    - `ensure_reuses_buffer_when_size_unchanged`
    - `ensure_destroys_old_and_creates_new_on_resize`（核对发包 opcode 顺序：`buffer_destroy(0)` → `pool_destroy(1)` → `create_pool(0)` + 收到 1 个 fd → `pool_create_buffer(0)`）
    - `destroy_clears_slot_and_sends_requests`

##### T1.3：将 `wayland.rs` 与 `layer_popup.rs` 切换至 `xime_wl::ShmBuffer`
- **目标**：消除 `wayland.rs` 和 `layer_popup.rs` 各自的 `Buffer`/`Buf` 与 `ensure_buffer`。
- **修改文件**：
  - `xime-rs/src/wayland.rs`
  - `xime-rs/src/layer_popup.rs`
- **关键函数 / 类型**：
  - `wayland.rs`：删除 `const SHM_FORMAT_ARGB8888`（L22）、`struct Buffer`（L60-66）、`Xime::ensure_buffer`（L1301-1335）；`Xime.buf` 改为 `Option<xime_wl::ShmBuffer>`；L1391 改为 `let b = xime_wl::ShmBuffer::ensure(&mut self.buf, &mut self.conn, self.shm_global, "xime-popup", w, h)?; b.shm.upload(&pixels); let buf_id = b.buffer;`。
  - `layer_popup.rs`：删除 `const SHM_FORMAT_ARGB8888`（L50）、`struct Buf`（L175-181）、`Win::ensure_buffer`（L717-747）；`Win.buf` 改为 `Option<xime_wl::ShmBuffer>`；L539 改用 `ShmBuffer::ensure(&mut self.buf, &mut self.conn, self.shm_global, "xime-layer-popup", f.pw, f.ph).map_err(|e| e.to_string())?`。
- **迁移注意事项**：
  - 核对 `layer_popup.rs` L447（收到 `closed` 事件）与 L674（换屏 `ensure_surface`）：换屏时连接仍存活，改调 `let _ = xime_wl::ShmBuffer::destroy(&mut self.buf, &mut self.conn);` 释放服务端对象；`closed` 时同样 `let _ = xime_wl::ShmBuffer::destroy(...)`（忽略 IO 错误），避免长期换屏泄漏 `wl_shm_pool`。
  - 确认两文件移除不再使用的 `use crate::shm::Shm;` 避免 unused import warning。

##### T1.4：将 `settings/window.rs` 切换至 `xime_wl::ShmBuffer`
- **目标**：消除设置页窗口的重复 `Buf` / `ensure_buf`。
- **修改文件**：
  - `xime-rs/src/settings/window.rs`
- **关键函数 / 类型**：
  - 删除 `struct Buf`（L78-84）与 **`Win::ensure_buf`**（L633-667，注意不是 `ensure_buffer`）；
  - `Win.buf` 改为 `Option<xime_wl::ShmBuffer>`；
  - `Win::draw()`（L688）改调 `ShmBuffer::ensure(&mut self.buf, &mut self.conn, self.shm_global, "xime-settings", pw, ph)`。
- **迁移注意事项**：
  - 保留 `XIME_SETTINGS_DIAG` 下的 `[diag] buffer 重建 {w}x{h} scale={} pool={} buffer={}` 诊断日志（可通过记录 `let prev_buf = self.buf.as_ref().map(|b| b.buffer);`，若 `ensure` 后 `b.buffer != prev_buf.unwrap_or(0)` 则打印，方便排查 `invalid object N`）。
  - 删掉 L650-651 那句过时注释（原注释误称 `PremultipliedRgbaColor` 与 ARGB8888 不需换字节，而 L701-705 已正确使用 `to_argb`）。
  - 检查 `Win::drop`（L718-728）是否需显式 `ShmBuffer::destroy`（进程紧接着退出，保持原样或顺带 destroy 均可，注意不要在 `Drop` 里 panic）。

#### 3. 验收命令与预期结果（在 `xime-rs/` 下执行）

**必须通过**：
```sh
cargo test -p xime-wl
cargo test --workspace
cargo tree -p xime-wl
```
- 预期结果：
  - `cargo test -p xime-wl`：通过原 `wire.rs` 4 项 + 新增 `buffer.rs` 3 项，0 warning；
  - `cargo test --workspace`：总测试数 ≥ 169（原 166 + 新增 3），全过，0 warning；
  - `cargo tree -p xime-wl`：依赖树**仅含 `libc`**。

**可选**：
```sh
cargo check --features embed-data --tests
```
- 预期结果：0 error、0 warning。

#### 4. 提交 / 回滚点
- 每个原子任务（T1.1–T1.4）均可独立编译提交；推荐至少在 **T1.2**（`xime-wl` 完备）和 **T1.4**（Phase 1 完结，打 tag `p1-phase1`）各做提交。
- **回滚方式**：任一步骤失败执行 `git reset --hard HEAD` 退回上一个任务提交；需整体放弃 Phase 1 执行 `git reset --hard p0-baseline`。

#### 5. 风险与易错点
- **字节流错位（MEMORY.md 坑点）**：`ShmBuffer::ensure` 内部走 `Conn::send`（已修复 `sendmsg` 部分写），严禁在 `buffer.rs` 绕过 `proto::*` 手拼 opcode；`buffer_destroy` 为 request 0、`pool_destroy` 为 request 1，不要写反。
- **版本读取脚本被 `[workspace]` 误伤**：不要在 `xime-rs/Cargo.toml` 写 `[workspace.package] version = ...`，确保 `[package]` 内的 `version = "0.4.0"` 是全文件首条 `version =`。
- **方法名误差**：`settings/window.rs` 里是 `ensure_buf` 而非 `ensure_buffer`，搜索替换时以实际源码为准。

---

### Phase 2：`xime-core` 抽离与零 GUI 依赖边界

#### 1. 前置条件与依赖
- 必须先完成 **Phase 1（T1.1–T1.4）**，确保 Workspace 配置与 `xime-wl` 稳定通过。

#### 2. 原子任务清单

##### T2.1：下沉 `app_name::normalize` 解除反向依赖 + 给 `popup::Style` 补 `PartialEq, Eq`
- **目标**：切断 `app_mode.rs` / `config.rs` 对主包模块 `app_name.rs` 的依赖（否则迁入 `xime-core` 必编译失败），并给 `Style` 补齐相等比较供 Phase 3 使用。
- **修改文件**：
  - `xime-rs/src/app_mode.rs`
  - `xime-rs/src/app_name.rs`
  - `xime-rs/src/config.rs`
  - `xime-rs/src/popup.rs`
- **关键函数 / 类型**：
  - `app_mode::normalize(raw: &str) -> String`（从 `app_name.rs` L65-74 原样迁入）
  - `app_name.rs`：`pub use crate::app_mode::normalize;`（原调用点与单测零改动）
  - `config.rs` L448：`let lc = crate::app_mode::normalize(program);`
  - `popup.rs` L50：`#[derive(Clone, Debug, PartialEq, Eq)] pub struct Style`
- **可见性调整**：`app_mode::normalize` 设为 `pub`。
- **迁移注意事项**：
  - 核对 `app_mode.rs` L35 改为直接调本地 `normalize(program)`。
  - 可顺带在 `app_mode.rs` 补一条 `normalize` 单测（保留 `app_name.rs` 原有 `normalize_handles_all_four_source_shapes` 不删）。

##### T2.2：升级 `session.rs` 与 `config.rs` 对外可见性
- **目标**：将主包前端（`wayland` / `fcitx_dbus` / `ibus` / `cli` / `settings`）所需符号从 `pub(crate)` 升为 `pub`，为跨 crate 迁移做零破坏准备。
- **修改文件**：
  - `xime-rs/src/session.rs`
  - `xime-rs/src/config.rs`
- **可见性调整清单（按源码逐行核对）**：
  - `session.rs`：
    - 常量与 re-export（L24-39, L71-80）：`IM_EN`, `IM_ZH`, `ST_SHIFT`, `ST_CAPSLOCK`, `ST_CTRL`, `ST_ALT`, `KS_SPACE`, `pub use crate::keymap::{KS_BACKSPACE, KS_DOWN, KS_EQUAL, KS_ESCAPE, KS_MINUS, KS_PAGE_DOWN, KS_PAGE_UP, KS_RETURN, KS_SHIFT_L, KS_SHIFT_R, KS_UP}`, `LAYOUT_HORIZONTAL`, `PAGE_SIZE`, `MODE_OSD_MS`
    - Trait 与结构体及字段（L88-130, L438-503）：`PopupSink`, `Global`（含 `pub inner: Mutex<GlobalInner>`）, `GlobalInner`（全部字段）, `Outcome`（全部字段）, `Snapshot`（全部字段）, `CtxInner`（全部字段）
    - 方法与自由函数（L42-68, L145-430, L455-989）：`page_range`, `punct_of`, `Global::*` 全部方法, `Snapshot::empty`, `Outcome::ignore`, `CtxInner::new`, `CtxInner::reset_all`, `key_zh`, `key_zh_with`, `key_en`, `key_en_with`, `commit_current`, `pick`, `snapshot`, `snapshot_with`, `ascii_letter`, `commit_upper_with`, `eff_chinese`, `toggle_mode`, `handle_key`
  - `config.rs`：
    - `AppRule::matches`（L419）：`pub(crate)` → `pub`
    - `Settings::apply`（L487）：`pub(crate)` → `pub`
- **迁移注意事项**：
  - 经全量 `grep pub(crate)` 核查，其余 16 个待迁模块（`data`, `dict`, `ngram`, `fuzzy`, `engine`, `en`, `zh`, `history`, `app_mode`, `im_state`, `keymap`, `font`, `emoji`, `emoji_vec`, `render`, `popup`）均无 `pub(crate)` 项。
  - 若 `GlobalInner` 仅需 `Global` 方法对外访问，也可把 `GlobalInner` 保留 `pub` 以便后续单测直接设置，不要漏掉 `Global::new` 等所有公开方法。

##### T2.3：创建 `crates/xime-core` 并迁入 18 个核心模块 + 适配 `data.rs` 路径
- **目标**：物理拆分 `xime-core`，实现核心引擎与 Wayland/DBus/X11/Slint 彻底隔离。
- **新建/修改文件**：
  - 新建 `xime-rs/crates/xime-core/Cargo.toml`
  - 新建 `xime-rs/crates/xime-core/src/lib.rs`
  - 移动 18 个文件从 `xime-rs/src/` → `xime-rs/crates/xime-core/src/`：
    `data.rs`, `dict.rs`, `ngram.rs`, `fuzzy.rs`, `engine.rs`, `en.rs`, `zh.rs`, `history.rs`, `app_mode.rs`, `im_state.rs`, `keymap.rs`, `font.rs`, `emoji.rs`, `emoji_vec.rs`, `render.rs`, `popup.rs`, `config.rs`, `session.rs`
  - 修改 `xime-rs/crates/xime-core/src/data.rs`
  - 修改 `xime-rs/Cargo.toml`
  - 修改 `xime-rs/src/main.rs`
- **关键函数 / 类型**：
  - `crates/xime-core/src/data.rs`：`candidate_dirs()` 与 `data_blob!` 宏。
- **迁移注意事项**：
  - `crates/xime-core/Cargo.toml`：
    ```toml
    [package]
    name = "xime-core"
    version = "0.1.0"
    edition = "2021"

    [features]
    default = []
    embed-data = []

    [dependencies]
    libc = "0.2"
    tiny-skia = { version = "0.12", default-features = false, features = ["std", "simd"] }
    ```
  - `crates/xime-core/src/data.rs` 两处路径修改（必须精确）：
    1. `embed-data` 宏（L158, L172）：`include_bytes!(concat!("../data/", $file))` → `include_bytes!(concat!("../../../data/", $file))`（从 `crates/xime-core/src/data.rs` 上溯 3 级到 `xime-rs/data/`）。
    2. 非 `embed-data` 的 `candidate_dirs()`（L68）：
       ```rust
       dirs.push(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../data"));
       dirs.push(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("data"));
       ```
       （`CARGO_MANIFEST_DIR` 为 `xime-rs/crates/xime-core`，`.join("../../data")` 精确落到 `xime-rs/data`）。
  - `xime-rs/Cargo.toml`：
    - `[workspace] members = [".", "crates/xime-core", "crates/xime-wl"]`
    - `[features] embed-data = ["xime-core/embed-data"]`
    - `[dependencies]` 新增 `xime-core = { path = "crates/xime-core" }`
  - `xime-rs/src/main.rs`：删除上述 18 个 `mod xxx;`，替换为：
    ```rust
    pub(crate) use xime_core::{
        app_mode, config, data, dict, emoji, emoji_vec, en, engine, font, fuzzy, history,
        im_state, keymap, ngram, popup, render, session, zh,
    };
    ```
    主包内 `wayland.rs` / `fcitx_dbus.rs` / `ibus.rs` / `ui_slint.rs` / `layer_popup.rs` / `x11_popup.rs` / `cli.rs` / `settings/*` 的现有 `crate::*` 引用可保持零修改即编译通过。

##### T2.4：清理主包冗余依赖并验证 `xime-core` 边界与 `embed-data` 构建
- **目标**：确认主包不再直接声明仅 `xime-core` 使用的 `tiny-skia`，并验证两种数据加载模式与零 GUI 依赖树。
- **修改文件**：
  - `xime-rs/Cargo.toml`（从主包 `[dependencies]` 移除 `tiny-skia`，先用 `grep -rn tiny_skia xime-rs/src/` 确认主包已零引用）
  - （可选，若按最小切片单独提 PR 2）顺带将 `xime-rs/build.sh` L71 改为 `cargo test --workspace --release`
- **迁移注意事项**：
  - 检查 `cargo test -p xime-core`、`cargo test -p xime-core --features embed-data` 不会触发 `build.rs`（Slint 编译），应秒级完成。
  - 检查是否有 `dead_code` warning 出现在 `xime-core`（因为 `xime-core` 是 lib crate，所有 `pub` 项默认不会触发 dead_code，但私有辅助函数仍需 0 warning）。

#### 3. 验收命令与预期结果（在 `xime-rs/` 下执行）

**必须通过**：
```sh
cargo test -p xime-core
cargo test -p xime-core --features embed-data
cargo test --workspace
cargo check --features embed-data --tests
cargo tree -p xime-core
```
- 预期结果：
  - `cargo test -p xime-core`：不触发 `slint-build`，数秒内全部通过（含 `data::tests::required_data_blobs_load_with_expected_magic`）；
  - `cargo test -p xime-core --features embed-data`：`include_bytes!` 路径正确，全部通过；
  - `cargo test --workspace`：全过，0 warning；
  - `cargo check --features embed-data --tests`：全过，0 warning；
  - `cargo tree -p xime-core`：**仅出现 `libc` 与 `tiny-skia` 及其纯 Rust 子依赖**，不含 `zbus` / `x11rb` / `slint` / `futures-lite`。

**可选**：
```sh
cargo test --workspace --release
```
- 预期结果：全过，0 warning。

#### 4. 提交 / 回滚点
- 推荐在 **T2.1+T2.2** 后提交一次（纯主包内前置整理），**T2.3+T2.4** 后提交并打 tag `p1-phase2`。
- **回滚方式**：失败时 `git reset --hard p1-phase1` 干净回到 Phase 1 完结态（含未跟踪的 `crates/xime-core/` 可用 `git clean -fd crates/xime-core` 清理，执行前先确认无其他未保存文件）。

#### 5. 风险与易错点
- **漏迁 `app_name::normalize`**：架构文档未提此依赖，未做 T2.1 直接搬文件必然编译报错。
- **相对路径数错层级**：`crates/xime-core/src/data.rs` 中 `include_bytes!` 是相对 `.rs` 文件所在目录（3 级 `../../../data/`），而 `CARGO_MANIFEST_DIR` 是相对 `Cargo.toml` 所在目录（2 级 `../../data`），两者层级不同，切勿写混。
- **工作目录敏感测试**：`cargo test -p xime-core` 与 `cargo test --workspace` 下 `env!("CARGO_MANIFEST_DIR")` 始终是 `crates/xime-core`，因此两处都能命中 `../../data`。

---

### Phase 3：`SharedSlint` 进程级共享渲染线程

#### 1. 前置条件与依赖
- 必须先完成 **Phase 2**（特别是 T2.1 给 `popup::Style` 补的 `PartialEq + Eq` 与 T2.3 稳定的模块布局）。

#### 2. 原子任务清单

##### T3.1：在 `src/ui_slint.rs` 实现 `SharedSlint` 渲染线程与无冲突单元测试
- **目标**：将进程级唯一的 `slint::platform::set_platform` 与 `!Send` 的 `SlintUi` 收口到单条命名线程 `xime-slint-render`，对外暴露 `Clone + Send + Sync` 的 `SharedSlint` 句柄。
- **修改文件**：
  - `xime-rs/src/ui_slint.rs`
- **关键函数 / 类型**：
  - `#[derive(Clone)] pub struct SharedSlint { tx: std::sync::mpsc::Sender<RenderReq> }`
  - `enum RenderReq`：
    - `Render { cands: Vec<String>, has_prev: bool, has_next: bool, scale: f32, style: Style, reply: Sender<(i32, i32, Vec<u32>)> }`
    - `RenderOsd { label: String, scale: f32, style: Style, reply: Sender<(i32, i32, Vec<u32>)> }`
    - `Reload { style: Style, reply: Sender<()> }`（可选预热接口，供 `maybe_reload_config` 提前生效）
  - `impl SharedSlint`：
    - `pub fn get(scale: f32, style: &Style) -> Option<SharedSlint>`：使用 `static SHARED: OnceLock<Option<SharedSlint>>`，首次初始化时 `thread::Builder::new().name("xime-slint-render".into())` 启动后台线程，在线程内调 `SlintUi::new(scale, style)`，用一次性 channel 回传 `bool`；成功返回 `Some(SharedSlint { tx })`，失败返回 `None`。
    - `pub fn render(&self, cands: &[String], has_prev: bool, has_next: bool, scale: f32, style: &Style) -> Option<(i32, i32, Vec<u32>)>`
    - `pub fn render_osd(&self, label: &str, scale: f32, style: &Style) -> Option<(i32, i32, Vec<u32>)>`
    - `pub fn reload(&self, style: &Style)`
  - 内部测试抽象：`trait RenderBackend`（真实实现 `impl RenderBackend for SlintUi`）+ `fn run_worker<B: RenderBackend>(mut backend: B, init_scale: f32, init_style: Style, rx: Receiver<RenderReq>)`。
- **迁移注意事项**：
  - **防交错竞态（核心设计点）**：每次 `Render` / `RenderOsd` 请求原子携带调用方的 `scale` 和 `style`，worker 线程保存 `cur_scale: f32` 与 `cur_style: Style`；仅当 `(scale - cur_scale).abs() >= 0.001` 时调 `set_scale(scale)`，仅当 `style != cur_style` 时调 `reload(&style)`，随后立即渲染并返回像素。这样 Wayland 1.5x 屏与 XWayland 1x 屏并发发请求绝不互相踩踏。
  - **保留 `SlintUi` 公有结构与全部方法不变**，供 `cli.rs` 的 `--ui-probe` / `--osd-probe` 直用。
  - **单元测试避坑**：在 `#[cfg(test)] mod tests` 中**绝不调用 `SharedSlint::get()` 或 `SlintUi::new()`**（否则与 `settings/view_slint.rs` 单元测试争抢全局 `set_platform`）。只用自定义 `MockBackend` 测 `run_worker`：
    - `worker_skips_redundant_scale_and_style_updates`
    - `worker_switches_scale_and_style_between_concurrent_callers`
    - `worker_handles_render_and_osd_requests`
  - **不改动 `settings/view_slint.rs`**：设置页是独立子进程（`xime --settings`），继续使用自己的 `install_platform()`，互不干扰。

##### T3.2：将 `src/wayland.rs` 切换为使用 `SharedSlint`
- **目标**：Wayland 前端不再直接持有 `SlintUi` 或直接调用 `SlintUi::new()`。
- **修改文件**：
  - `xime-rs/src/wayland.rs`
- **关键函数 / 类型**：
  - `Xime.slint_ui`（L162）：`Option<ui_slint::SlintUi>` → `Option<ui_slint::SharedSlint>`
  - `Xime::new()`（L197）：`ui_slint::SlintUi::new(init_scale, &style)` → `ui_slint::SharedSlint::get(init_scale, &style)`
  - `Xime::apply_scale()`（L301）：更新 `self.scale = scale;` 后直接走重渲染分支（渲染请求自带新 `self.scale`）
  - `Xime::maybe_reload_config()`（L1172）：`if let Some(ui) = &self.slint_ui { ui.reload(&self.style); }`
  - `Xime::popup_update()`（L1354-1368）：改为调用 `ui.render_osd(&shown[0], self.scale, &self.style)` 与 `ui.render(&shown, has_prev, has_next, self.scale, &self.style)`；若渲染线程异常返回 `None` 则安全 `return self.popup_hide()` 或回退。
- **迁移注意事项**：
  - 核对 `make_test_xime()`（L1739）的 `slint_ui: None` 仍能无缝编译（单测不触碰 Slint 线程）。

##### T3.3：将 `src/layer_popup.rs` 切换为使用 `SharedSlint`（顺带根治重连与换屏退化）
- **目标**：`layer_popup` 复用进程级 `SharedSlint`，修复断线自愈 `Win::new()` 与多屏改 `scale` 触发二次 `set_platform` 退回 Canvas 的两个真实 bug。
- **修改文件**：
  - `xime-rs/src/layer_popup.rs`
- **关键函数 / 类型**：
  - 导入：`use crate::ui_slint::SharedSlint;`（移除 `SlintUi`）
  - `Win.ui`（L210）：`Option<SlintUi>` → `Option<SharedSlint>`
  - `Win::new()`（L260）：改调 `SharedSlint::get(scale, &win.style)`
  - `Win::render()`（L631-646）：**彻底删除 L633-637 的 `self.ui = SlintUi::new(...)` 错误代码**；直接调用 `ui.render_osd(..., scale as f32, &self.style)` / `ui.render(shown, false, false, scale as f32, &self.style)`。
- **迁移注意事项**：
  - 若 `SharedSlint::render` 返回 `None`（极罕见的渲染线程意外退出），回退到下方的手写 `Canvas` 分支，保持原有健壮性。
  - 保留 `XIME_POPUP_RENDER=canvas|legacy|atlas` 强制回退 Canvas 的调试开关。

##### T3.4：将 `src/x11_popup.rs` 切换为使用 `SharedSlint`
- **目标**：`x11_popup` 同样接入 `SharedSlint`，确保与 Wayland 前端同进程共存时不会撞 `set_platform`。
- **修改文件**：
  - `xime-rs/src/x11_popup.rs`
- **关键函数 / 类型**：
  - 导入：`use crate::ui_slint::SharedSlint;`
  - `Win`（L115-128）：`ui: Option<SharedSlint>`，并新增 `scale: f32` 字段记住初始化解析出的 `XIME_SCALE`（原仅在 `SlintUi::new(scale, &style)` 时传入未保存）
  - `Win::new()`（L210）：改调 `SharedSlint::get(scale, &style)`
  - `Win::show()`（L289-325）：改为调 `ui.render_osd(..., self.scale, &self.style)` / `ui.render(&shown, false, false, self.scale, &self.style)`，保留按 `max_w` 真实宽度截断候选循环。
- **迁移注意事项**：
  - `Win::show()` 中当 `ui.render` 返回 `None` 时应安全回退 `Canvas` 分支而非 panic。

#### 3. 验收命令与预期结果（在 `xime-rs/` 下执行）

**必须通过**：
```sh
cargo test --workspace
cargo build --release
./target/release/xime --ui-probe /tmp/xime-p1-ui.bmp nihao
./target/release/xime --osd-probe /tmp/xime-p1-osd.bmp EN
ls -lh /tmp/xime-p1-ui.bmp /tmp/xime-p1-osd.bmp
```
- 预期结果：
  - `cargo test --workspace`：全过，0 warning（尤其确认 `settings::view_slint::tests` 稳定通过，连跑 3 次 `cargo test --workspace` 无随机冲突）；
  - `--ui-probe` / `--osd-probe` 正常输出非空 BMP 文件并打印物理像素尺寸。

**可选（若 Slice 3 独立合入，本项升级为必须通过 —— 真实 GUI 按键 + 截图验收）**：
- 通过 `xime-unit-run` 启测试版 Wayland/DBus 前端与不透明深色终端 `konsole --separate --profile xime-keytest -p tabtitle=KEYTEST`；
- 用 `YDOTOOL_SOCKET=/run/user/1000/.ydotool_socket ydotool type 'nihao'` 真实按键，并用 `spectacle -b -n -d 1 -o /tmp/p1-phase3.png` 截图核验候选条圆角、字体与 HiDPI 清晰度（非旧版 Canvas 锯齿图集）。

#### 4. 提交 / 回滚点
- `T3.1` 单独提交（纯新增 `SharedSlint` 与 mock 测试），`T3.2`、`T3.3`、`T3.4` 可各自提交或合并提交；Phase 3 完成后打 tag `p1-phase3`。
- **回滚方式**：失败时 `git reset --hard p1-phase2`。

#### 5. 风险与易错点
- **架构文档风险表 — `set_platform` 单次限制与线程亲和性**：`MinimalSoftwareWindow` 与 `CandidateBar` 为 `!Send`，严禁把任何 Slint 对象传出 `xime-slint-render` 线程，channel 里只传纯 Rust 数据（`Vec<String>`、`Style`、`f32`、`Vec<u32>`）。
- **测试进程内 `set_platform` 冲突（源码实测发现）**：`settings/view_slint.rs` 已在主包测试进程占用 `set_platform`，绝不可在 `ui_slint.rs` 单元测试中启动真实 `SharedSlint`。
- **多前端交错设 `scale` 竞态（源码实测发现）**：必须由 `Render` / `RenderOsd` 单条消息原子携带 `scale` + `style`，不可拆成「先 `SetScale` 再 `Render`」两步 RPC。
- **`x11_popup.rs` 丢 `scale`**：原代码未在 `Win` 结构体上保存 `scale`，迁移时务必补上 `scale: f32` 字段。

---

### Phase 4：`xime --both` 单进程多前端与状态收口

#### 1. 前置条件与依赖
- **硬前置**：必须先完成 **Phase 3（T3.1–T3.4）**，确保 Wayland 主线程与 DBus 候选窗线程共用 `SharedSlint`。

#### 2. 原子任务清单

##### T4.1：`single_instance.rs` 引入 `LockGuard` + `xime-core::session::Global` 扩展共享接口
- **目标**：支持 Wayland 退出降级纯 DBus 时显式释放 `xime.lock`，并为 `Xime` 接入 `Arc<Global>` 准备好隔离测试与状态变更检测接口。
- **修改文件**：
  - `xime-rs/src/single_instance.rs`
  - `xime-rs/crates/xime-core/src/session.rs`
- **关键函数 / 类型**：
  - `single_instance.rs`：
    - `pub struct LockGuard(Option<RawFd>);` + `impl Drop for LockGuard`（当 `Some(fd)` 时 `unsafe { libc::close(fd) }`）
    - `pub fn try_lock_guard() -> Option<LockGuard>`（内部调用 `acquire()`：`Lock::Acquired(fd) => Some(LockGuard(Some(fd)))`、`Lock::Unavailable => Some(LockGuard(None))`、`Lock::Busy => None`）
    - 保留 `pub enum Lock`（**不加 `Drop`**）和 `pub fn try_lock()`，保持既有测试不破；新增单测 `lock_guard_releases_on_drop` 验证 `drop(guard)` 后立即可再次加锁。
  - `crates/xime-core/src/session.rs`：
    - `pub fn Global::with_initial(chinese: bool, variant: Variant, verbose: bool, tag: &'static str) -> Arc<Global>`（不读 `im_state` 文件，供 `--en` 和单测隔离使用）
    - `pub fn Global::sync_shared_changed(&self) -> Option<bool>`（读 `im_state::read()`，若与内存 `g.chinese` 不同则更新并返回 `Some(zh)`，一致或无文件返回 `None`；`sync_shared(&self)` 直接委托它）
- **迁移注意事项**：
  - **严禁**直接给 `enum Lock` 实现 `Drop`，否则 `try_lock()` 会在返回前立刻关闭锁 fd！
  - `Global` 所有方法保持「锁内零阻塞 I/O」约定（注意：`im_state::write` 仅写几字节到 tmpfs，若要更严格可在 `Global::toggle()` / `set_im()` 中先释放锁再写 `im_state::write(now)`——推荐顺手改成锁外写文件）。

##### T4.2：改造 `src/wayland.rs` 的 `Xime` 持有共享 `Arc<Global>`
- **目标**：消除 Wayland 前端孤立的 `chinese` / `variant` 副本，使 Wayland 与 DBus 前端实时共享中英态、简繁态与活跃应用覆盖状态。
- **修改文件**：
  - `xime-rs/src/wayland.rs`
  - `xime-rs/src/main.rs`（同步更新现有纯 Wayland 路径对 `Xime::new` 的调用，保证本提交即可编译）
- **关键函数 / 类型**：
  - `Xime` 结构体：移除 `chinese: bool`（L141）与 `variant: zh::Variant`（L154），新增 `global: std::sync::Arc<session::Global>`；
  - `Xime::new(...)`：去掉 `start_english: bool` 与 `variant: zh::Variant`（或从 `global.variant()` 读），新增参数 `global: Arc<session::Global>`；
  - `eff_chinese(&self) -> bool`：`self.sess.chinese_override.unwrap_or_else(|| self.global.chinese())`；
  - `toggle_language(&mut self)`：
    - `Some(cur)` 分支：更新 `self.sess.chinese_override = Some(now)`、`app_mode::set(p, now)`，**并调用 `self.global.set_active_override(Some(now))`**；
    - `None` 分支：调用 `self.global.toggle()` + `self.global.set_active_override(None)`；
    - OSD 仍只走 Wayland 自己的 `self.osd_flash()`（**不要**调用 `self.global.flash_mode(...)`）；
  - `Ctrl+Shift+F`（L890-898）：`let v = self.global.toggle_variant(); self.sess.engine.set_variant(v);`；并在按键入口（L848 `sync_shared_im` 附近）同步 `self.sess.engine.set_variant(self.global.variant());`；
  - `apply_app_mode(&mut self)`（L991-1009）：设置 `self.sess.chinese_override = override_;` 后同步调用 `self.global.set_active_override(override_);`；在 `deactivate`（v2 L620+ / v1 L718+）时调用 `self.global.set_active_override(None);`；
  - `sync_shared_im(&mut self)`（L966-985）：改为 `if let Some(zh) = self.global.sync_shared_changed() { self.sess.reset_all(); let _ = self.popup_hide(); ... }`；
  - 单测修复（L1665-1746, L2022, L2058, L2093）：`make_test_xime()` 构造 `Global::with_initial(true, zh::Variant::Hans, false, "test")`；L2022/2058/2093 改为通过 `x.global.inner.lock().unwrap().chinese = ...` 设定（不碰磁盘 `xime-im-state`）。
- **迁移注意事项**：
  - `main.rs` 现有纯 Wayland 入口构造 `Global` 时保留 `--en` 语义：若 `english == true`，用 `Global::with_initial(false, variant, verbose, "xime")`；否则用 `Global::new(variant, verbose, "xime")`。
  - 检查 `wayland.rs` 顶部是否还有未用的 `use crate::im_state;`（应可移除，避免 warning）。

##### T4.3：改造 `src/fcitx_dbus.rs` 支持同进程 `spawn_in_process` 与失败隔离
- **目标**：让 fcitx5 DBus 前端可以作为后台线程与 Wayland 前端共享同一个 `Arc<Global>` 运行，并保证 DBus 异常/丢名绝不误杀 Wayland 前端。
- **修改文件**：
  - `xime-rs/src/fcitx_dbus.rs`
- **关键函数 / 类型**：
  - 新增内部共享函数：`pub(crate) fn run_with_global(global: Arc<Global>, variant: Variant, exit_on_name_loss: bool, ready_tx: Option<std::sync::mpsc::Sender<bool>>) -> Result<(), String>`
  - 保留既有入口：`pub fn run(variant: Variant, verbose: bool) -> Result<(), String>`（创建独立 `Global::new(variant, verbose, "xime-dbus")`，调 `run_with_global(global, variant, true, None)`，保持独立 `--dbus` 模式行为 100% 不变）
  - 新增同进程入口：
    ```rust
    pub(crate) struct DbusHandle {
        pub(crate) owned: bool,
        pub(crate) join: std::thread::JoinHandle<Result<(), String>>,
    }
    pub(crate) fn spawn_in_process(global: Arc<Global>, variant: Variant) -> Option<DbusHandle>
    ```
- **迁移注意事项**：
  - **启动握手**：在 `Builder::session().name(...).build().await` 成功后，立即 `if let Some(tx) = ready_tx.take() { let _ = tx.send(true); }`；若建连接/抢服务名失败，发送 `false`、打印明确日志（例如「org.fcitx.Fcitx5 已被占用，同进程 DBus 前端跳过，Wayland 前端继续运行」）并返回 `Ok(())` 退出线程——**绝不调用 `std::process::exit`**。
  - **运行中丢失服务名（L882-885）**：
    - `exit_on_name_loss == true`（独立 `--dbus`）：保留原 `std::process::exit(3);`；
    - `exit_on_name_loss == false`（`--both` 同进程）：打印日志 `eprintln!("xime-dbus: 丢失服务名 {svc}，停止 DBus 线程（Wayland 前端继续运行）");` 并 `break;` 退出循环（切勿调用 `std::process::exit(3)`）。
  - **候选窗加载时机**：`install_popup(&global, cfg.popup_backend, style)` 在 DBus 线程成功申请到 `svc` **之后**再执行（避免服务名被占用时白起一条 `layer_popup`/`x11_popup` 线程！）。注意核对独立 `--dbus` 模式下顺序调整是否安全（实际上先抢服务名再启 popup 线程更合理，连失败时都不留悬空 popup 线程）。
  - **注意 `Controller::toggle`（L746-751）**：保持只调 `self.global.toggle()` + `self.global.flash_mode(None)`；在 `--both` 下 Wayland 前端不会受此 OSD 干扰。
  - **锁粒度复核**：确认 `fcitx_dbus.rs` 全文不存在「持 `Global` 锁或 `CtxInner` 锁跨 `.await`」的情况（当前实现已严格在锁外 await，修改时切勿破坏）。

##### T4.4：在 `src/main.rs` 与 `src/cli.rs` 实现 `--both` 模式、降级与锁释放
- **目标**：落地单进程多前端主入口 `xime --both`，实现无 Wayland/GNOME 降级、Wayland 失败/`no_seat` 释放 `xime.lock` 并守候 DBus 线程的完整生命周期管理。
- **修改文件**：
  - `xime-rs/src/main.rs`
  - `xime-rs/src/cli.rs`
- **关键函数 / 类型**：
  - `main.rs`：
    - 拆分辅助函数 `fn should_skip_wayland() -> bool`（检查无 `WAYLAND_DISPLAY` 且无 `WAYLAND_SOCKET`，或 `XDG_CURRENT_DESKTOP` 含 `gnome` / `unity` 大小写不敏感）
    - 新增 `fn run_both(...)` 分支处理 `--both`
    - 既有纯 Wayland 分支改用 `single_instance::try_lock_guard()`
  - `cli.rs`：
    - `usage()` 补充 `--both` 说明，并修正 `--dbus` 过时互斥文案（L55）及按应用分默认输入法过时文案（L80）。
- **迁移注意事项（逐分支严格核对）**：
  1. `xime --both` 进入流程：
     - `let global = if english { session::Global::with_initial(false, variant, verbose, "xime") } else { session::Global::new(variant, verbose, "xime") };`
     - `app_name::start_service(verbose);`（同进程只启一次，提供 `org.xime.Focus`，Wayland 与 DBus 直接共享内存 `Cache.win_pos` 与 `Cache.pushed`）。
     - **分支 A（无 Wayland / GNOME）**：`should_skip_wayland() == true` → 不拿 `xime.lock`，主线程直接运行 `fcitx_dbus::run_with_global(global, variant, true, None)`（此时相当于纯 DBus 守护，丢名可退出让系统重建）。
     - **分支 B（尝试拿 `xime.lock`）**：
       - `let lock = single_instance::try_lock_guard();`
       - 若 `lock.is_none()`（会话已有另一个 Wayland 前端）：
         - **执行时确认**：直接退出 0（推荐，语义与纯 Wayland 一致，避免与已有 `--both` 实例抢 DBus）还是尝试仅起 DBus 补位？建议先按「直接打印提示并退出 0，除非会话无 `org.fcitx.Fcitx5` 持有者」——最稳妥是直接尝试 `spawn_in_process`：若已有实例占了 `org.fcitx.Fcitx5` 它立刻返回 `owned=false` 并退出 0；若还没人占它就接管 DBus 并守候！这样连「先起了纯 Wayland，后又执行 `xime --both`」的场景也能优雅补齐 DBus 半边。
       - 若 `lock.is_some()`：
         - 后台启动 `let dbus = fcitx_dbus::spawn_in_process(global.clone(), variant);`（等待最多 3 秒握手，拿到 `owned` 状态）；
         - 主线程构造 `Xime::new(..., global.clone())` 并执行 `x.run()`；
         - **降级边界**：如果 `Xime::new` 返回 `None`、或 `x.run()` 返回 `Err`/`Ok`、或 `x.no_seat == true`：
           1. **立即 `drop(lock)` 释放 `xime.lock`**（确保绝不挡住随后由 KWin 拉起的 Wayland 实例！）；
           2. 若 `let Some(handle) = dbus` 且 `handle.owned` 且 `!handle.join.is_finished()`：打印日志「Wayland 前端已退出，已释放单实例锁，继续守候同进程 DBus 前端」，调用 `handle.join.join()` 等待 DBus 线程结束（退出码按其结果决定）；
           3. 否则若 Wayland 出错或 `no_seat`，按原语义 `std::process::exit(1)`。
  2. **确认独立模式完全不变**：`xime`（无参）、`xime --dbus`、`xime --ibus`、`xime --settings`、`xime --check` 等全部保持向后兼容。

##### T4.5：补充单进程跨前端状态互通与降级单元测试
- **目标**：用自动化单元测试锁定 Phase 4 的核心不变量（跨前端状态同步、OSD 隔离、锁释放、历史共享）。
- **修改文件**：
  - `xime-rs/src/wayland.rs`（或 `xime-rs/crates/xime-core/src/session.rs`）
  - `xime-rs/src/single_instance.rs`
- **新增测试（一律英文 `snake_case`）**：
  - `shared_global_syncs_chinese_and_variant_between_wayland_and_dbus`：构造共享 `Arc<Global>`，验证 DBus 侧 `global.toggle()` / `global.toggle_variant()` 后 Wayland 侧 `eff_chinese()` / `global.variant()` 立即生效，反向亦然，无需读写磁盘文件。
  - `wayland_toggle_does_not_trigger_dbus_popup_osd`：给共享 `Global` 挂上 `FakeSink`，Wayland 侧切换语言，断言 `FakeSink` 未收到任何 `show`/`hide` 调用（验证 OSD 表面隔离）。
  - `lock_guard_allows_reacquire_after_drop`：验证显式 `drop(guard)` 释放 flock 后同一路径可立刻重新加锁（模拟 Wayland 退化纯 DBus 后 KWin 重新拿锁）。
  - `should_skip_wayland_detects_x11_and_gnome`：把环境判定逻辑抽成纯函数 `should_skip_wayland_env(wayland_display, wayland_socket, desktop)` 覆盖无变量 / GNOME / Unity / KDE / Hyprland 五种组合。

#### 3. 验收命令与预期结果（在 `xime-rs/` 下执行）

**必须通过（命令行回归）**：
```sh
cargo test --workspace --release
cargo check --features embed-data --tests
cargo build --release
./target/release/xime --help | grep -- '--both'
./target/release/xime --query nihao
./target/release/xime --check
```
- 预期结果：
  - `cargo test --workspace --release`：全部通过（含新增 4 项单测），0 warning；
  - `--help` 正确展示 `--both`；`--query` / `--check` 正常。

**必须通过（本机真实 GUI 按键 + 截图验收，严格按 MEMORY.md 纪律）**：
1. **服务名占用隔离验证（不连坐 Wayland）**：
   - 使用 `XIME_FCITX_NAME` 或在已有 `org.fcitx.Fcitx5` 持有者时启动测试实例，确认日志打印 DBus 跳过，Wayland 前端仍存活。
2. **真机单进程 `--both` 双端互通 + 截图验收**：
   - 停掉现有输入法后，用 `~/.local/bin/xime-unit-run xime-p1-both /home/skyitachi/lab/x-input/xime-rs/target/release/xime --both --verbose` 启动；
   - 验证同一 PID 同时持有 `xime.lock` 与 `org.fcitx.Fcitx5`：`busctl --user list | grep org.fcitx.Fcitx5` 与 `pgrep -a -x xime`（应仅有 1 个 `xime --both` 进程）；
   - 用 `xime-unit-run` 起不透明深色终端 `konsole --separate --profile xime-keytest -p tabtitle=KEYTEST`（Wayland 路径或 `QT_IM_MODULE=fcitx` DBus 路径分别测试）；
   - 用 `YDOTOOL_SOCKET=/run/user/1000/.ydotool_socket ydotool type 'nihao'` 触发候选窗，用 `spectacle -b -n -d 1 -o /tmp/p1-phase4-zh.png` 截图并用 `convert ... -crop ... -resize 200%` 放大肉眼确认候选窗显示正常、位置准确（不压字、无偏移）；
   - 在一端按 `Shift` 切英文（确认仅触发端弹一次 OSD，不双弹），切到另一端立刻打字验证状态实时同步；
   - 在一端选一个非常用词上屏后，立刻在另一端输入同拼音验证历史提频即时生效。

#### 4. 提交 / 回滚点
- 推荐提交节点：`T4.1` → `T4.2` → `T4.3` → `T4.4+T4.5`，Phase 4 全部通过后打 tag `p1-phase4`。
- **回滚方式**：失败时 `git reset --hard p1-phase3`（因为 `xime-both` 脚本尚未改，随时可安全回退到双进程）。

#### 5. 风险与易错点
- **架构文档风险表 — KDE `WAYLAND_SOCKET` 席位与锁争用**：`--both` 退化为纯 DBus 前必须先 `drop(lock)`；务必验证 `LockGuard::drop` 在 `Xime::new == None`、`x.run()` 失败、`x.no_seat == true` 三条退出路径全部执行到。
- **架构文档风险表 — 双前端 OSD 冲突**：Wayland 走 `self.osd_flash()`（`input_popup_surface`），DBus 走 `Global::flash_mode()`（`PopupSink`），切勿在 Wayland 侧误调 `global.flash_mode()`。
- **架构文档风险表 — 单进程锁粒度**：严禁在持有 `Global::inner` 或 `Decoder` 锁期间执行 D-Bus `.await`、Wayland socket 写或 `history` 文件压缩。
- **单测污染宿主运行时文件（源码实测发现）**：`wayland.rs` 单测若误用 `Global::new()` 会读到本机真实 `$XDG_RUNTIME_DIR/xime-im-state`，导致本机切过英文时单测莫名失败；必须使用 `Global::with_initial(...)`。
- **DBus 线程 `exit(3)` 误杀 Wayland**：务必确认 `fcitx_dbus.rs:884` 仅在 `exit_on_name_loss == true` 时调用 `std::process::exit(3)`。

---

### Phase 5：脚本瘦身、构建与打包对齐、文档收口

#### 1. 前置条件与依赖
- 必须先完成 **Phase 4（T4.1–T4.5）** 并完成 `--both` 真机基本验证。

#### 2. 原子任务清单

##### T5.1：瘦身 `xime-rs/packaging/xime-both`（545 行 → ~150 行）
- **目标**：移除 shell 层的双进程 supervisor（`start_dbus` / `supervise_dbus` / `DBUS_CHILD` / `WAYLAND_CHILD`），将默认路径收敛为 `exec "$XIME" --both "$@"`，同时保留 KDE 兜底与完整 CLI 契约。
- **修改文件**：
  - `xime-rs/packaging/xime-both`
- **关键函数 / 逻辑**：
  - 保留对外 CLI 参数：无参、`--dbus-only`、`--status`、`-h/--help`（未知参数返回 2）；
  - 保留 `ensure_dbus_service`（写 `$XDG_DATA_HOME/dbus-1/services/org.fcitx.Fcitx5.service`，`Exec=$_b --dbus-only`，压过系统 fcitx5）；
  - **`--dbus-only` 或无 Wayland / GNOME 会话**：`ensure_dbus_service` → `exec "$XIME" --dbus`；
  - **正常 Wayland 会话（wlroots 系，或由 KWin 传入 `WAYLAND_SOCKET`）**：`ensure_dbus_service` → `exec "$XIME" --both "$@"`；
  - **KDE 无 `WAYLAND_SOCKET` 兜底（`[ -z "${WAYLAND_SOCKET:-}" ] && kde_im_entry_is_xime`）**：
    1. **先**调 `ensure_dbus_service`；
    2. **不抢先起 `xime --dbus`**（关键修正：避免抢走 `org.fcitx.Fcitx5` 导致 KWin 拉起的 `xime --both` 退化为双进程！）；
    3. 调 `ensure_kwin_im` 触发 KWin 拉起 `xime.desktop`（其 `Exec=/usr/bin/xime-both` 带 `WAYLAND_SOCKET`，自然走 `exec "$XIME" --both` 同进程持双前端）；
    4. 写入 `PID_FILE`（兼容 `xime-switch` 的 `xime_both_pids` 停止逻辑），在前台运行 `kwin_seat_watchdog`（5s 轮询 `wayland_front_alive`，缺席位时 30s 限频调 `ensure_kwin_im quiet`；收到 `INT/TERM/HUP` 清理 `PID_FILE` 后 `exit 0`）。
    5. **执行时确认**：若 `ensure_kwin_im` 失败且 `dbus_name_owned` 为假（例如 KWin 拒绝拉起），是否在该分支 fallback 执行 `exec "$XIME" --dbus` 以保证 X11/XWayland 应用至少可用？建议加上此兜底判断（先等 `ensure_kwin_im`，仅在 KWin 3 秒未拉起且 `org.fcitx.Fcitx5` 无人持有时打印告警并 `exec "$XIME" --dbus`）。
  - **`--status` 兼容展示**：
    - `proc_is_both`：检测 `/proc/$p/cmdline` 含 `--both`；
    - `proc_is_dbus`：检测含 `--dbus` 或 `--both`；
    - `proc_is_wayland`：检测不含 `--dbus` 且不含 `--ibus`（自然覆盖 `--both` 与裸 `xime`）；
    - 当 `find_wayland_pid` 与 `find_dbus_pid` 为同一 PID 时，清晰展示「单进程 --both（PID xxx）」，同时继续兼容旧双进程展示。
- **迁移注意事项**：
  - 严格遵守 POSIX `sh`（本机 `/bin/sh` 为 `dash`），禁止 bashism（数组、`[[ ]]`、`local` 需慎用、动态 fd 重定向等）。
  - 保持顶部 `set -eu`；`xime-both --status` 在无进程运行时退出码必须仍为 `0`。

##### T5.2：更新关联打包脚本与配置文件
- **目标**：确保所有周边脚本能正确识别单进程 `xime --both` 进程，文案与注释与新架构一致。
- **修改文件**：
  - `xime-rs/packaging/xime-reconnect-shell`
  - `xime-rs/packaging/xime-switch`
  - `xime-rs/packaging/xime.service`
  - `xime-rs/packaging/xime.desktop`
  - `xime-rs/packaging/xime-compat`（仅核对/按需微调注释）
  - `xime-rs/packaging/xime-install`（仅核对/按需更新注释）
- **关键改动点**：
  - `packaging/xime-reconnect-shell` L39：`grep -q -- '--dbus'` → `grep -qE -- '--(dbus|both)'`；更新 L36/44 注释与日志为 `xime --dbus / --both`。
  - `packaging/xime-switch`：
    - 核对 `stop_xime()`（L174-209）：`systemctl stop xime.service` → 杀 `xime_both_pids`（覆盖 KDE watchdog）→ `pkill -x xime`（命中单进程 `--both`）→ 等退出 → 删 `DBUS_SERVICE`，流程已完整覆盖；
    - 更新 L16-17、L29、L163、L165、L193、L321 等处「双进程模式」注释/提示为「单进程多前端模式」。
  - `packaging/xime.service` 与 `packaging/xime.desktop`：`ExecStart=/usr/bin/xime-both` / `Exec=/usr/bin/xime-both` 路径不变，仅更新注释说明 `xime-both` 已改为 `exec xime --both` 单进程多前端。
  - `packaging/xime-compat`：核对 L174-177（Wayland 传空参走 `xime-both`、X11 传 `--dbus-only`）与 L302 `pgrep -a -x xime` 均已天然兼容 `--both`。
  - `packaging/xime-install`：核对 L117 安装脚本列表与 L163 注释。

##### T5.3：更新 `xime-rs/build.sh` 测试覆盖 Workspace 并验证构建与打包产物
- **目标**：确保 `./build.sh` 跑满 Workspace 全部子包单测，且 deb / Arch 包产物与二进制体积符合预期。
- **修改文件**：
  - `xime-rs/build.sh`（L71 `cargo test --release` → `cargo test --workspace --release`）
- **迁移注意事项**：
  - 验证 `packaging/build-deb.sh` 与 `packaging/build-arch.sh` 在 Workspace 下正确读取 `VERSION`、打包 `target/release/xime` 与 10 个 `data/*.bin` 及所有 `packaging/*` 脚本。
  - 核查 `ls -lh target/release/xime` 保持 ~10 MB 量级（未误开 `embed-data` 导致回弹到 ~55 MB）。
  - **执行时确认**：按 `.workbuddy/memory/MEMORY.md` 的版本号约定，P1 新增 `--both` 功能入口属于功能更新，应询问用户/协调者是否在本阶段通过 `sh scripts/bump-version.sh --minor` 将版本从 `0.4.0` 抬至 `0.5.0`（如抬位，须将更新后的 `xime-rs/Cargo.toml` 与 `xime-rs/Cargo.lock` 一并提交）。

##### T5.4：更新文档并执行最终全链路回归与真机截图验收
- **目标**：同步用户与开发者文档，并在本机完成最终端到端验收。
- **修改文件**：
  - `README.md`
  - `xime-rs/README.md`
  - （可选，**执行时确认**）更新 `docs/p1-architecture-plan.md` 顶部状态为「已完成」。
- **文档更新要点**：
  - 更新架构说明：Workspace 三包布局（`xime` / `xime-core` / `xime-wl`）、`SharedSlint` 渲染线程、`xime --both` 单进程多前端、`xime-both` 瘦身启动器；
  - 将「双进程模式」描述更新为「单进程多前端模式（`xime --both`，`xime-both` 自动包装）」，同时说明仍保留 `--dbus` / `--ibus` 独立模式兼容。

#### 3. 验收命令与预期结果（在 `xime-rs/` 下执行）

**必须通过（语法、编译、单测、CLI、打包）**：
```sh
sh -n packaging/xime-both packaging/xime-reconnect-shell packaging/xime-switch packaging/xime-setup packaging/xime-compat packaging/xime-install packaging/build-deb.sh packaging/build-arch.sh build.sh
cargo test --workspace --release
cargo test -p xime-core
cargo test -p xime-wl
cargo check --features embed-data --tests
./build.sh
ls -lh target/release/xime dist/
./target/release/xime --query nihao
./target/release/xime --bench
./target/release/xime --check
./target/release/xime --ui-probe /tmp/xime-p1-final-ui.bmp nihao
./target/release/xime --osd-probe /tmp/xime-p1-final-osd.bmp 中
sh packaging/xime-both --status
```
- 预期结果：
  - 所有脚本 `sh -n` 退出码 0；
  - `cargo test --workspace --release` 全过、0 warning；
  - `./build.sh` 成功产出 `.deb` 与（若有 `bsdtar`）Arch 包，且第 4 步输出包含 `xime-wl`、`xime-core`、`xime` 三个包的 `test result: ok.`；
  - `target/release/xime` 体积保持 ~9.5–11 MB 量级；
  - `xime-both --status` 正确展示运行状态且退出码 0。

**必须通过（本机真实安装 + 按键注入 + 截图验收）**：
1. 用 `sh packaging/xime-install --no-build` 安装到 `~/.local/bin`（或按本机现有安装前缀确认，避免新旧路径错位）；
2. 重启会话中的输入法（KDE 下按 `xime-switch fcitx5` → `xime-switch xime` 让 KWin 经 `xime.desktop` → `xime-both` 拉起单进程 `xime --both`）；
3. 执行 `xime-both --status` 与 `pgrep -a -x xime`：确认**仅存在一个 `xime --both` 进程**同时接管 Wayland 席位与 `org.fcitx.Fcitx5`；
4. 用 `xime-unit-run` 起不透明深色 `konsole --separate --profile xime-keytest -p tabtitle=KEYTEST`，用 `YDOTOOL_SOCKET=/run/user/1000/.ydotool_socket ydotool type 'nihao'` 真实打字并 `spectacle` 截图确认候选窗显示正确、切中英 OSD 正常、上屏正常；
5. 验证 `xime-reconnect-shell` 在 `XIME_NO_SHELL_RESTART=1` 或干跑场景下能识别到 `--both` 进程 PID（不再报「未找到 xime --dbus 进程」）。

**可选**：
```sh
XIME_TARGET="" cargo build --release --features embed-data
```
- 预期结果：便携单文件构建仍可顺利编出（验证完毕后切回默认构建以免影响后续 `dist/` 体积）。

#### 4. 提交 / 回滚点
- 推荐提交节点：`T5.1` → `T5.2` → `T5.3` → `T5.4`，全量验收通过后打 tag `p1-complete`（若抬版本则同步提交 `0.5.0` release commit）。
- **回滚方式**：若切换默认 `xime-both` 后在 KDE 或特定桌面发现异常，可单独 `git revert` T5.1 提交（回退 `packaging/xime-both` 到双进程脚本），`xime --both` 与 Phase 1–4 成果全部不受影响。

#### 5. 风险与易错点
- **架构文档风险表 — 外部脚本 grep `--dbus` 失效**：除 `xime-reconnect-shell` 与 `xime-both --status` 外，执行 T5.2 前建议在 `xime-rs/packaging/` 再跑一次 `grep -rn -- '--dbus' packaging/` 确认无遗漏。
- **KDE `xime.service` 与 KWin 竞态抢 `org.fcitx.Fcitx5`（源码实测发现）**：`xime-both` 在 KDE 无 `WAYLAND_SOCKET` 时**绝不可**先起 `xime --dbus`，必须先 `ensure_kwin_im` 让 KWin 拉起 `xime --both` 拿满双前端；同时因为 `xime.service` 配置了 `Restart=always`，该分支必须前台驻留 watchdog，不能直接 `exit 0` 触发 systemd 每 2 秒重启循环。
- **新旧二进制/脚本路径错位**：本机可能同时存在 `/usr/bin/xime-both` 与 `~/.local/bin/xime-both`，验收前务必核对 `xime.desktop` 的 `Exec=` 与实际在跑的进程路径一致（`xime-install` 会自动校验）。

---

## 五、附录：P1 完成后需紧接着处理的遗留项（≤10 条）

1. **P2 规划落地评估**：按架构演进路线，待 P1 在 KDE / Hyprland / X11 稳定运行后，再评估是否推进「无感热重载 `[apps]` 规则到运行中的 `InputMethod`（当前 `fcitx_dbus.rs:565` 仍需重启才生效）」以及「`layer_popup` / `x11_popup` 样式热重载（读取最新 `config.ini` 并通过 `SharedSlint` 即时生效）」。
2. **清理遗留文件侧信道（降级为兼容模式后的进一步收口）**：`xime-im-state` 与 `xime-focus-window` 在单进程 `--both` 下已非主路径，仅作为独立 `--dbus` / `--ibus` 兼容兜底；后续若确认不再需要双进程并行，可补充过期清理逻辑（会话退出/启动时清陈旧文件）。
3. **KDE 下 `xime-switch fcitx5` 清理用户级 `org.fcitx.Fcitx5.service`**：现行 `xime-switch` 的 `kde_switch` 分支未调用 `stop_xime()`，切回 `fcitx5` 时若残留 `~/.local/share/dbus-1/services/org.fcitx.Fcitx5.service` 可能在特定时序下误激活 `xime-both --dbus-only`，建议后续单独修复并实测。
4. **`xime-rs` 根包提取轻量 `lib.rs`（可选）**：若后续需要编写跨模块黑盒集成测试（如独立进程的 `tests/shared_slint_real.rs` 真实 Slint 渲染并发测试，彻底避开与 `settings/view_slint.rs` 的 `set_platform` 冲突），可考虑给根包增设薄 `src/lib.rs`。
5. **`settings/window.rs` X11 窗口后端支持**：目前 `xime --settings` 在纯 X11 会话下仅支持 `--print` / `--set`；P1 保持单二进制入口不变，后续可复用 `x11rb` 补齐 X11 设置窗口。
6. **主包 `crate::*` 导入风格统一清理**：P1 为最小化 diff 在 `main.rs` 使用 `pub(crate) use xime_wl::{...}` 与 `pub(crate) use xime_core::{...}` 做平滑桥接；后续可在低峰期分批把主包内部引用改写为显式 `xime_core::*` / `xime_wl::*`，让模块归属一目了然。
7. **基准回归对比记录**：P1 完成后在真机记录双进程 vs 单进程 `--both` 的 RSS 内存对比（预期共享 `Decoder` + `history` + `SharedSlint` + 单进程开销后内存显著下降）及 `--bench` 延迟数据，回填进文档。
