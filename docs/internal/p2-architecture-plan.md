# xime P2 架构与可执行任务计划

> **状态**：已完成（2026-12-13，`xime` v0.6.0；P2-1～P2-4 全部落地并通过真机验收）
> **前置基线**：P1 已完成并发布 `xime` v0.5.0（commit `fb232b5`，tag `p1-complete`；Workspace 三包 + `SharedSlint` + 单进程 `xime --both` + `xime-both` 瘦身）
> **目标读者**：执行者（Claude Code）
> **日期**：2026-12-13
> **规模总览**：4 个 Phase（P2-1～P2-4），共 **12 个原子任务**（每个任务一次可编译提交）
>
> **执行结果**：12 项全部完成并分阶段提交（tag `p2-phase1`～`p2-phase4`）。workspace 189 项测试通过。
> 真机 KDE 验收：`xime-switch fcitx5` 清理完整（服务文件删除、xime/看门狗全退、35 秒后 fcitx5 仍稳定持有服务名）→
> 切回单个 `xime --both` 0.6.0；Wayland 与**已打开**的 XWayland 窗口均验证候选窗样式
> （浅色横排 → 深色竖排 → 深色 3 列网格）与 `[apps]` 规则（`konsole=en`）热重载，全程 PID 不变。

---

## 一、P2 目标与边界

### 1.1 核心定位

P2 **不是**又一次大结构或 Workspace 拆分。P1 已经用三包 Workspace（`xime` / `xime-core` / `xime-wl`）、`SharedSlint` 共享渲染线程和单进程 `xime --both` 把进程与模块边界拉直；P2 聚焦**「运行期配置全前端热更新 + 侧信道状态收口 + KDE 切换清理时序修补」**，把 P1 落地后用户能直接感知到的最后一公里断层彻底补齐：

1. **配置全前端热更新**：在 `xime --settings`（或手工编辑 `~/.config/xime/config.ini`）修改 `[apps]` 规则或候选窗外观（布局、列数、主题、颜色、度量）后，**Wayland 与 DBus（`layer_popup` / `x11_popup`）双端、以及已打开的旧窗口均无需重启输入法即可生效**——兑现 [`settings/schema.rs:77`](../../xime-rs/src/settings/schema.rs)「改完立刻生效，不用重启输入法」的界面承诺。
2. **文件侧信道降级收口**：在单进程 `xime --both` 下消除陈旧 `xime-focus-window` 误读与每键热路径反复打开 `xime-im-state` 的无谓 I/O，同时保持对独立 `--dbus` / `--ibus` 及 `xime-both --status` 的 100% 兼容。
3. **KDE 切换清理闭环**：修复 KDE 下 `xime-switch fcitx5` 残留用户级 `org.fcitx.Fcitx5.service` 与 `xime-both` 看门狗反噬 KWin VirtualKeyboard 的时序缺陷。

### 1.2 纳入 P2 vs 明确不做 / 推迟

| 分类 | 项目 | 结论与理由 |
|---|---|---|
| **纳入 P2** | 共享运行时配置存储 `ConfigStore` + 高精度 `config::stamp()` | 统一配置真相源，彻底消除 1 秒/等长改写漏检 |
| **纳入 P2** | Wayland + DBus（含已存在 `InputContext`）的 `[apps]` 热重载 | 不重绑 D-Bus 对象，改 `[apps]` 免重启生效 |
| **纳入 P2** | `layer_popup` + `x11_popup` 样式热重载 + `Controller1::ReloadConfig` | 复用 P1 `SharedSlint` 原子携带 `style` 能力，改动极小、收益直接 |
| **纳入 P2** | `xime-focus-window` / `xime-im-state` 侧信道卫生与节流 | 消除 `--both` 下的陈旧偏移污染与每键读盘开销 |
| **纳入 P2** | KDE `xime-switch fcitx5` 清理时序 + `xime-both` 看门狗自退 | 消除切回 `fcitx5` 时被 D-Bus 激活抢回服务名及 30 秒反复翻 VirtualKeyboard 的真实缺陷 |
| **不做 / 推迟** | `popup_backend` 运行期热切换（`auto`/`layer`/`x11`/`client` 互切） | 需动态销毁/重建 Wayland/X11 popup 线程，复杂度与风险不成比例；[`settings/schema.rs:103`](../../xime-rs/src/settings/schema.rs) 已明确提示「改了要重启输入法才对 DBus 前端生效」，P2 仅在重载检测到变化时打印日志提示 |
| **不做 / 推迟** | 引入 `notify` / `inotify` 第三方 crate | 违背极简依赖与静态体积目标；增强版 `stamp()` + 400ms 节流 + `Controller1::ReloadConfig` 主动通知已实现保存即生效 |
| **不做 / 推迟** | `settings/window.rs` 的 X11 窗口后端 | 独立 UI 专题，与 P2 运行期热更新无关，推迟到 P3+ |
| **不做 / 推迟** | 根包拆 `src/lib.rs` 或主包 `crate::*` 批量改 `xime_core::*` | 纯风格整理，非 P2 核心目标，可后续独立小 PR 处理 |
| **不做 / 推迟** | C 版 `wayland-ime/` 任何改动 | 已冻结，严禁修改 |

---

## 二、现状与根因（按当前 `fb232b5` 源码核实）

### 2.1 `[apps]` 规则在 Wayland 与 DBus 双端都是启动快照

1. **DBus 前端**：
   - [`xime-rs/src/fcitx_dbus.rs:562-569`](../../xime-rs/src/fcitx_dbus.rs) 的 `InputMethod.apps: Vec<AppRule>` 在 `run_with_global`（L861, L872）启动时读取一次，注释直言「改 `[apps]` 后要重启 xime-dbus 才生效」。
   - 更隐蔽的是 [`xime-rs/src/fcitx_dbus.rs:598-609`](../../xime-rs/src/fcitx_dbus.rs)：每个 `InputContext` 在 `CreateInputContext` 时计算一次 `chinese_override` 并冻结在 `CtxInner` 内；即便 `InputMethod` 重载了 `[apps]`，**已经打开的 Konsole / 微信 / WPS 窗口**仍不会生效，除非在 `focus_in`（L143-157）或按键入口感知规则版本变化。
2. **Wayland 前端（抽查源码额外发现）**：
   - [`xime-rs/src/wayland.rs:132-133, 251`](../../xime-rs/src/wayland.rs) 的 `Xime.apps` 同样只在 `Xime::new()` 时加载一次。
   - [`xime-rs/src/wayland.rs:1145-1167`](../../xime-rs/src/wayland.rs) 的 `maybe_reload_config()` 只重新调用 `parse_style(&self.args)`，**从未更新 `self.apps`**；且仅在 `refresh()`（L1173，打字刷候选时）调用，未在 `apply_app_mode()`（L975，切窗口激活时）调用。

### 2.2 `layer_popup` / `x11_popup` 候选窗样式是启动快照

1. [`xime-rs/src/layer_popup.rs:71, 84, 181, 636, 649, 657`](../../xime-rs/src/layer_popup.rs)：`Popup::spawn(style: Style)` 把启动时的 `style` 捕获进线程闭包，传给 `Win::new(style.clone())`。即便 `Win` 以后支持改样式，断线自愈 `loop` 重建 `Win::new` 时也会被旧闭包变量打回原形。
2. [`xime-rs/src/x11_popup.rs:68, 73, 122, 300, 309, 345`](../../xime-rs/src/x11_popup.rs)：`Win.style` 同样是启动快照，永不更新。
3. [`xime-rs/src/fcitx_dbus.rs:861-867`](../../xime-rs/src/fcitx_dbus.rs)：启动时直接 `Settings::load()`，未叠加 `main.rs` 的 CLI 覆盖（`--popup` / `--popup-cols` / `--theme`），在 `--both` 下可能出现 Wayland 与 DBus 样式不一致。
4. [`xime-rs/src/fcitx_dbus.rs:755`](../../xime-rs/src/fcitx_dbus.rs)：`Controller::reload_config(&self)` 当前为空实现 `{}`，外部（`fcitx5-remote -r` 或 `xime --settings`）无法主动触发重载。

### 2.3 `config::stamp()` 存在 1 秒粒度 + 等长改写盲区（源码实测发现）

- [`xime-rs/crates/xime-core/src/config.rs:618-632`](../../xime-rs/crates/xime-core/src/config.rs) 的 `stamp()` 仅组合了 `modified().as_secs()`（整秒）与 `md.len()`（字节数）。
- 当用户在同 1 秒内做**等长修改**（例如 `[apps]` 里 `konsole = zh` → `konsole = en`、`cols = 3` → `cols = 4`），或脚本连发 `--settings --set` 时，`stamp()` 返回完全相同的值导致静默漏检。
- 实际上 [`xime-rs/src/settings/model.rs:239-241`](../../xime-rs/src/settings/model.rs) 是通过写 `.ini.tmp` 再 `rename` 原子替换 `config.ini` 的，每次保存都会变更 **inode (`st_ino`)** 与 **纳秒时间戳 (`subsec_nanos`)**，把这两项纳入 `stamp()` 即可彻底消灭盲区。

### 2.4 文件侧信道在 `--both` 下已降级，但仍存在陈旧误读与热路径读盘

1. **`xime-focus-window`**：
   - [`xime-rs/src/app_name.rs:96-123, 160-161, 264-269`](../../xime-rs/src/app_name.rs)：`--both` 模式下 `FocusService` 与 DBus 前端同进程运行，内存 `Cache.win_pos` 已经是最权威真相。
   - 但当 `lock().win_pos` 为 `None`（刚启动尚未收到 KWin 推送，或桌面无焦点窗口时），`window_offset()`（L267）仍会回读 `$XDG_RUNTIME_DIR/xime-focus-window`，可能读到**上一次已死进程留下的陈旧窗口坐标**导致候选窗偏移。
   - 此外 `publish_offset`（L107）每次收到 KWin 保活推送都要做一次 `fs::read_to_string` 读盘比对。
2. **`xime-im-state`**：
   - [`xime-rs/crates/xime-core/src/session.rs:358, 383, 410-420`](../../xime-rs/crates/xime-core/src/session.rs) 与 [`xime-rs/src/wayland.rs:848`](../../xime-rs/src/wayland.rs)、[`xime-rs/src/fcitx_dbus.rs:270`](../../xime-rs/src/fcitx_dbus.rs)：单进程 `--both` 下两前端已经直接共享 `Arc<Global>`，但**每一次按键**仍会调用 `im_state::read()` 打开并读取 `$XDG_RUNTIME_DIR/xime-im-state`。
   - 注意：`packaging/xime-both --status`（L244-253）以及独立 `--dbus` / `--ibus` 进程仍读取 `xime-im-state`，因此**不能删除写盘逻辑**，只能降级热路径读盘与清理陈旧状态。

### 2.5 KDE `xime-switch fcitx5` 清理时序缺陷与 `xime-both` 看门狗反噬

1. [`xime-rs/packaging/xime-switch:346-398, 432-436`](../../xime-rs/packaging/xime-switch)：
   - KDE 路径直接调 `kde_switch "$target"` 后退出，**从未执行 `stop_xime()` 中的关键清理**：
     - 未停掉 `xime.service` 与驻留的 `xime-both` 看门狗（`xime_both_pids`）；
     - 未删除用户级 `$DBUS_SERVICE`（`~/.local/share/dbus-1/services/org.fcitx.Fcitx5.service`）。
   - 更致命的是两段式切换（L372-379）：当 `target = fcitx5` 时，第一段 `other=$(kde_xime_desktop)` 会把 `kwinrc` 设为 `xime.desktop` 并 `sleep 2`——KWin 趁机拉起 `xime-both`，**把刚刚删掉的 `$DBUS_SERVICE` 又重新写回去**；第二段切 `fcitx5.desktop` 时，在 `xime` 退出释放 `org.fcitx.Fcitx5` 到 `fcitx5` 接管之间的空窗期，任意应用按键都会通过残留的 `$DBUS_SERVICE` 激活 `xime-both --dbus-only`，导致 `fcitx5` 抢不到服务名！
2. [`xime-rs/packaging/xime-both:198-211`](../../xime-rs/packaging/xime-both)：
   - `kwin_seat_watchdog` 循环中只检查 `wayland_front_alive`，**从未复核 `kde_im_entry_is_xime`**。用户用 `xime-switch fcitx5` 切走后，`xime.lock` 一释放，未停止的看门狗就会每 30 秒通过 `busctl` 把 KWin 的 `/VirtualKeyboard enabled` 翻一次 `false -> true`，干扰正在运行的 `fcitx5`。

---

## 三、P2 架构设计

### 3.1 共享运行时配置模型：`xime_core::config::ConfigStore`

#### 选型对比与决策

| 方案 | 依赖 | 读路径开销 | 多线程/跨前端一致性 | 结论 |
|---|---|---|---|---|
| **`Arc<ConfigStore>`（`RwLock<ConfigSnapshot>` + `AtomicU64` + 节流 `Mutex<ReloadGate>`）** | **零新依赖**（纯 `std`） | `AtomicU64::load` 纳秒级快路径 + 读锁纯内存 clone | 进程内单一真相源，Wayland / DBus / Popup 全共享 | **采用** |
| `tokio/async` watch channel | 需引入额外 crate 或自建分发 | 需为每个订阅者建通道 | 断线重连需重新订阅 | 过重，不选 |
| `inotify` 后台线程 | 需封装 libc inotify + 处理目录 rename 事件 | 低 | `config.ini` 由 `tmp -> rename` 替换，文件级 watch 会失效必须 watch 父目录，边界复杂 | 收益不抵复杂度，不选 |

#### 核心结构设计（位于 `xime-rs/crates/xime-core/src/config.rs`）

```text
                        ┌────────────────────────────────────┐
  config.ini (原子写) ──►│  ConfigStore (Arc 进程级唯一实例)   │
  /etc/xime/config.ini   │  ├── gate: Mutex<ReloadGate>       │◄── 400ms 节流 + 高精度 stamp()
  CLI overrides          │  ├── reload_io: Mutex<()>          │◄── 串行化磁盘重载（不持 RwLock）
                         │  ├── gen: AtomicU64                │◄── 任意配置变化 +1（快路径无锁读）
                         │  ├── apps_gen: AtomicU64           │◄── 仅 [apps] 变化 +1（IC 快路径无锁读）
                         │  └── inner: RwLock<ConfigSnapshot> │◄── 锁内纯内存，零 I/O
                         └───────┬──────────┬──────────┬──────┘
                                 │          │          │
              ┌──────────────────┘          │          └───────────────────┐
              ▼                             ▼                              ▼
       Wayland Xime                 fcitx_dbus 前端                  Popup 线程
  - apply_app_mode(): maybe_reload   - InputMethod: create_ic 查    - layer_popup::Win
    + app_default(p)                   最新 apps                    - x11_popup::Win
  - refresh(): maybe_reload          - InputContext: focus_in /       每次 show() 前
    + 同步 style + SharedSlint         process_key 比对 apps_gen      maybe_reload() + style()
      .reload(&style)                - Controller::reload_config()    直接传入 SharedSlint::render
                                       调 force_reload()              （原子携带 style，零竞态）
```

关键类型与方法：

1. **`CliOverrides`**（`#[derive(Clone, Default, Debug, PartialEq, Eq)]`）：
   - `pub layout: Option<Layout>`
   - `pub cols: Option<usize>`
   - `pub theme: Option<Theme>`
   - 每次从磁盘重载 `Settings` 后，自动将 `CliOverrides` 叠加上去生成最终 `Style`，保证命令行参数（`--popup` / `--popup-cols` / `--theme`）在热重载后依然具有最高优先级。
2. **`ConfigSnapshot`**（`#[derive(Clone, Debug)]`）：
   - `pub settings: Settings`
   - `pub style: Style`（预先合成好的 `popup::Style`，避免每次渲染重复拼装）
   - `pub generation: u64`
   - `pub apps_generation: u64`
3. **`ConfigStore`**：
   - `pub fn load(overrides: CliOverrides) -> Arc<ConfigStore>`：真实启动入口，加载初始配置并记录初始 `stamp()`。
   - `pub fn from_settings(settings: Settings, overrides: CliOverrides) -> Arc<ConfigStore>`：供单元测试构造离盘配置（不读宿主 `~/.config/xime/config.ini`）。
   - `pub fn with_loader<F>(...) -> Arc<ConfigStore>`（或内部支持自定义 `loader: Box<dyn Fn() -> (u64, Settings) + Send + Sync>`）：供单元测试完整模拟磁盘变更、等长改写与节流行为，零临时文件竞态。
   - `pub fn maybe_reload(&self) -> bool`：
     1. 短暂拿 `gate: Mutex<ReloadGate>`，若距上次检查 `< 400ms` 立即返回 `false`；否则更新 `checked_at = now`，取出 `prev_stamp` 并**释放 `gate`**；
     2. **锁外**调用 `stamp()`（仅做 2 次 `stat` 系统调用），若 `new_stamp == prev_stamp` 返回 `false`；
     3. 进入 `reload_inner(Some(new_stamp))`：拿 `reload_io` 互斥（防止多线程同时读盘），**在 `RwLock` 写锁外**调 `Settings::load()` + 叠加 `CliOverrides` 生成新 `Style`；
     4. 仅在最后拿 `inner.write()` 做纯内存替换，对比 `old.settings != new.settings || old.style != new.style` 决定是否递增 `gen`，对比 `old.settings.apps != new.settings.apps` 决定是否递增 `apps_gen`，更新 `gate.stamp = new_stamp`，释放写锁，锁外打印一行重载日志（若 `popup_backend` 变化则附带「需重启生效」提示）。
   - `pub fn force_reload(&self) -> bool`：跳过 400ms 节流与 `stamp()` 短路，直接走 `reload_inner(None)`（供 `Controller1::ReloadConfig` 使用）。
   - 零锁 / 极短读锁访问器：
     - `pub fn generation(&self) -> u64`（`AtomicU64::load(Ordering::Acquire)`）
     - `pub fn apps_generation(&self) -> u64`（`AtomicU64::load(Ordering::Acquire)`）
     - `pub fn style(&self) -> Style`（短读锁 clone）
     - `pub fn app_default(&self, program: &str) -> Option<bool>`（短读锁执行纯内存 `match_app`）
     - `pub fn popup_backend(&self) -> PopupBackend`（启动选后端用）

#### 高精度 `config::stamp()`

在 [`xime-rs/crates/xime-core/src/config.rs`](../../xime-rs/crates/xime-core/src/config.rs) 抽出 `pub fn stamp_paths(paths: &[PathBuf]) -> u64`（`stamp()` 调用 `stamp_paths(&watched_paths())`）：
- 对每个路径：
  - 若 `std::fs::metadata(p)` 成功：混入 `mtime.as_secs()`、`mtime.subsec_nanos() as u64`、`md.len()`，以及 `#[cfg(unix)] md.ino()`（经 FNV-1a / 素数乘法混合，避免加法抵消）；
  - 若文件不存在：混入固定缺失哨兵常量（例如 `0x9e37_79b9_7f4a_7c15`），保证「删掉 `config.ini`」与「存在空文件」指纹不同。

### 3.2 `[apps]` 规则无重绑热重载（覆盖新旧窗口）

1. **为什么无需重绑 D-Bus 对象**：
   - `zbus::ObjectServer` 注册在 `/org/freedesktop/portal/inputmethod` 上的 `InputMethod` 与 `/org/freedesktop/portal/inputcontext/<id>` 上的 `InputContext` 只需要持有不可变引用 `config: Arc<ConfigStore>`，无需销毁或重新导出任何 D-Bus 对象路径。
2. **新建上下文路径（`InputMethod::create_input_context`）**：
   - 先 `self.config.maybe_reload()`；
   - 解析 `chinese_override = program.as_deref().and_then(|p| app_mode::get(p).or_else(|| self.config.app_default(p)))`；
   - 将当前 `apps_gen = self.config.apps_generation()` 传入 `InputContext::new(...)`。
3. **已打开旧窗口路径（`InputContext`）**：
   - `InputContext` 增加字段 `config: Arc<ConfigStore>`，并在 `CtxInner`（或 `InputContext` 内受 `inner: Mutex` 保护的包装结构）增加 `apps_gen: u64`；
   - 新增辅助方法 `InputContext::refresh_app_rule_if_needed(&self)`，在 `focus_in()` 与 `process_key_event()` 入口调用：
     1. 调 `self.config.maybe_reload()`（400ms 节流内不碰磁盘）；
     2. 快路径：`let latest = self.config.apps_generation();`；在短锁内对比 `st.apps_gen == latest` → **99.99% 情况直接返回**，零磁盘读、零规则匹配（微信每键发 `FocusIn` 毫无负担）；
     3. 仅当 `st.apps_gen != latest` 时：取 `program = st.program.clone()` 释放 `inner` 锁 → 锁外计算 `new_ov = program.as_deref().and_then(|p| app_mode::get(p).or_else(|| self.config.app_default(p)))` → 重新拿 `inner` 锁写回 `st.chinese_override = new_ov; st.apps_gen = latest;` 并通知 `self.global.set_active_override(new_ov)`（仅当 `st.focused` 为 true 时更新全局活跃覆盖）。
   - **语义边界（遵循既有优先级）**：用户手动切换后写入 `app-modes.tsv` 的记忆仍高于 `[apps]` 规则；若用户希望新 `[apps]` 规则覆盖旧记忆，点设置页「清空记忆」或跑 `xime --clear-app-modes` 即可。
   - **执行时确认**：用户只点「清空记忆」（`app_mode::clear()`）而**未修改 `config.ini`** 时，已打开的 DBus 窗口要不要也感知 `app-modes.tsv` 变化？当前 `app_mode` 每次 `get()` 直接读盘，若要支持「清空记忆后已开窗口立即回退到 `[apps]`」，只需在 `ConfigStore` 或 `app_mode` 侧一并纳入 `app-modes.tsv` 的 `stamp` 到 `apps_gen` 即可（仅多 1 次 `stat`，极其轻量，推荐在 T2.2 执行时确认是否顺手纳入）。
4. **Wayland 路径（`wayland::Xime`）**：
   - `Xime` 移除 `apps`、`cfg_stamp`、`cfg_checked`，改持 `config: Arc<ConfigStore>` 与 `cfg_gen: u64`；
   - `sync_config(&mut self)`：调 `self.config.maybe_reload()`，若 `let g = self.config.generation(); g != self.cfg_gen`，更新 `self.cfg_gen = g`、`self.style = self.config.style()`，并调 `SharedSlint::reload(&self.style)`；
   - 在 `apply_app_mode()`（窗口激活时）与 `refresh()`（刷候选时）均调用 `self.sync_config()`；`apply_app_mode()` 直接调 `self.config.app_default(p)` 替代旧 `config::match_app(&self.apps, p)`。

### 3.3 Popup 样式热重载（零改造复用 `SharedSlint`）

1. P1 落地的 [`xime-rs/src/ui_slint.rs:859-898`](../../xime-rs/src/ui_slint.rs) 已经实现了每次 `Render` / `RenderOsd` 原子携带 `style: Style`，渲染线程自动比对 `style != &*cur_style` 并按需调用 `backend.reload(style)`。
2. 因此 `layer_popup` 与 `x11_popup` 只需极小改造：
   - `Popup::spawn(config: Arc<ConfigStore>) -> Option<Popup>`（并保留 `Popup::spawn_with_style(style: Style)` 给 `cli.rs` 的离线弹窗测试命令 `--popup-layer-test` / `--popup-x11-test`）；
   - `Win` 持有 `config: Arc<ConfigStore>`，不再持固定 `style: Style`；
   - 在 `Win::show()` 顶部执行：
     ```rust
     self.config.maybe_reload();
     let style = self.config.style();
     ```
     并将 `&style` 传给 `self.render(..., &style)`（`layer_popup`）及 `SharedSlint::render` / `Canvas::paint`（`x11_popup`）；
   - `layer_popup` 的断线自愈 `loop` 每次调用 `Win::new(config.clone())`，重连天然拿到最新样式，彻底消灭「重连退回启动样式」的隐患。
3. **主动通知加速（T2.4）**：
   - `fcitx_dbus.rs` 的 `Controller::reload_config(&self)` 实现为调用 `self.config.force_reload()`（同时在 `popup_backend` 变化时打日志提示重启）；
   - `settings/mod.rs` 在 `App::save()` 与 `set_from_cli()` 写盘成功后，best-effort 调一次 session D-Bus 的 `org.fcitx.Fcitx5` `/controller` `org.fcitx.Fcitx.Controller1.ReloadConfig`（超时 ≤ 300ms，失败完全静默忽略）。
   - 这样：走 `xime --settings` 保存 → **0ms 立即生效**；手改 `config.ini` → **≤ 400ms 自动生效**。

### 3.4 文件侧信道兼容与清理策略

| 侧信道文件 | `--both` 单进程下角色 | 独立 `--dbus` / `--ibus` / 脚本角色 | P2 收口策略 |
|---|---|---|---|
| `$XDG_RUNTIME_DIR/xime-focus-window` | 冗余（`FocusService` 与 DBus 同进程共享 `Cache.win_pos`） | 独立 `--dbus` 依赖它读另一进程收到的 KWin 客户区偏移 | 1. `app_name.rs` 新增 `SERVICE_OWNED: AtomicBool`；<br>2. `serve()` 成功绑定 `org.xime.Focus` 前清陈旧文件、绑定后置 `true`；<br>3. `window_offset()` 当 `SERVICE_OWNED == true` 时**只读内存 `Cache.win_pos`**，绝不回读磁盘陈旧偏移；<br>4. `publish_offset` 加内存 `last_published` 去重，消除每次 KWin 保活的 `fs::read_to_string`，且所有磁盘 I/O 保持在 `Cache` 锁外 |
| `$XDG_RUNTIME_DIR/xime-im-state` | 降级为外部可见状态导出 | `xime-both --status`（L244-253）与独立 `--ibus`/`--dbus` 读取它 | 1. 保留 `im_state::write`（已在锁外写），保证 `--status` 与 `--ibus` 零破坏；<br>2. 在 `im_state.rs` 新增 `stamp() -> u64` 与 `clear()`；<br>3. `Global::sync_shared_changed()` 增加节流（例如 500ms）+ `stamp` 缓存（仅在 `im_state` 变更时读取），消除 `--both` 每次按键 `open+read` 磁盘；<br>4. **执行时确认**：是否在 `--both` 启动时若未传 `--en` 且无其他运行中前端，是否清理陈旧 `xime-im-state`（默认建议**保留**重启恢复上次中英习惯，不强制清空，仅做热路径读盘节流） |

### 3.5 KDE `xime-switch fcitx5` 与 `xime-both` 看门狗收口策略

1. **`packaging/xime-both`（T4.1）**：
   - `kwin_seat_watchdog()` 每轮循环（5 秒）在调用 `ensure_kwin_im` 前增加：
     ```sh
     if ! kde_im_entry_is_xime; then
         pidfile_clear
         exit 0
     fi
     ```
   - 这样一旦 `kwinrc` 切离 xime，看门狗在 5 秒内自动退场并清理 `xime-both.pid`，绝不再去翻 KWin 的 `/VirtualKeyboard enabled`。
2. **`packaging/xime-switch`（T4.2）**：
   - 当 `kde_switch fcitx5` 执行时，严格按以下顺序操作：
     1. 停掉 `xime.service`（若安装）并终止 `xime_both_pids` 看门狗（避免切换中拉回 xime）；
     2. 提前删除 `$DBUS_SERVICE`（`~/.local/share/dbus-1/services/org.fcitx.Fcitx5.service`）；
     3. 执行 KDE 两段式切换（保留「占位 → `sleep 2` → 目标 `fcitx5.desktop`」触发 KWin 6.6 重载的既有机制）：
        - **关键防重生点**：若第一段占位用的是 `xime.desktop`，KWin 会在 `sleep 2` 期间短暂拉起 `xime-both` 并重新写入 `$DBUS_SERVICE`；因此在切往 `fcitx5` 时：
          - 优先**执行时确认**：实测第一段写入空值 `""`（卸载当前虚拟键盘）→ `sleep 1` → 写入 `fcitx5.desktop` 是否稳定触发 KWin 6.6 拉起 `fcitx5`；
          - 若 KWin 6.6 仍必须写非空 `.desktop` 才触发变更，则在第二段写入 `fcitx5.desktop` **前/后**再次 `rm -f "$DBUS_SERVICE"` 并等待/清理残留 `xime` 进程，确保 `org.fcitx.Fcitx5` 归属 `fcitx5`；
     4. 等 `fcitx5` 启动后（原有 10 秒轮询），额外核查并打印 `org.fcitx.Fcitx5` 持有者状态（若意外被残留 `xime` 抢占则告警/清理）。

### 3.6 失败隔离与锁粒度硬规约

1. **锁内绝不做 I/O**：`ConfigStore` 的 `RwLock` 内部只做结构体赋值、clone 与 `match_app` 字符串匹配；`fs::metadata` / `fs::read_to_string` 全部在 `RwLock` 之外执行。
2. **绝不跨 `.await` 持锁**：`fcitx_dbus.rs` 中 `InputContext::inner` 与 `ConfigStore` 读锁在所有 D-Bus `SignalEmitter` `.await` 之前释放。
3. **配置损坏容错**：若用户把 `config.ini` 改坏（非法颜色、非法 `[apps]` 值、空文件、权限错误），`Settings::load()` 回退到有效字段或默认设置，**绝不 panic**；若临时文件替换瞬间读取失败，保留上一次有效 `ConfigSnapshot`。
4. **D-Bus 主动通知失败隔离**：`settings` 保存后调 `Controller1.ReloadConfig` 设短超时（≤ 300ms），任何总线不可达/服务未运行错误完全吞掉，不阻塞保存成功提示。

---

## 四、分阶段可执行任务清单（P2-1～P2-4）

---

### Phase 1（P2-1）：共享运行时配置底座 `ConfigStore` 与高精度 `stamp()`

#### 1. 前置条件与依赖
- 完成「第八节：执行前检查清单」，确认基线处于 `p1-complete`（`fb232b5`）且 `cargo test --workspace --release` 177 项全绿。

#### 2. 原子任务清单

##### T1.1：升级 `xime-core::config::stamp()` 消除 1 秒与等长改写盲区
- **目标**：让配置文件指纹覆盖纳秒时间戳、Unix inode、文件大小与缺席哨兵，彻底解决同秒内等长改写（如 `zh`↔`en`、`cols=3`↔`4`）漏检问题。
- **修改文件**：
  - `xime-rs/crates/xime-core/src/config.rs`
- **关键函数 / 类型**：
  - 新增 `pub fn stamp_paths(paths: &[PathBuf]) -> u64`
  - 修改 `pub fn stamp() -> u64`（改为 `stamp_paths(&watched_paths())`）
- **实现要点**：
  - 使用 FNV-1a 64-bit 混合（`const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325; const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;`），逐字节/逐字段混入 `mtime_secs`、`mtime_subsec_nanos`、`len()`、`#[cfg(unix)] md.ino()`；文件不存在时混入固定哨兵常量。
  - 新增英文 `snake_case` 单测：
    - `stamp_changes_on_same_length_atomic_rename`（同秒内通过 `tmp -> rename` 把 `konsole = zh\n` 改为 `konsole = en\n`，断言 `stamp_paths` 必变）
    - `stamp_distinguishes_missing_and_empty_file`（断言文件不存在 vs 空文件指纹不同）

##### T1.2：在 `xime-core::config` 实现 `CliOverrides`、`ConfigSnapshot` 与 `ConfigStore`
- **目标**：建立进程级线程安全配置存储，封装节流检测、无锁版本快路径、锁外磁盘重载与 CLI 覆盖叠层。
- **修改文件**：
  - `xime-rs/crates/xime-core/src/config.rs`
- **关键函数 / 类型**：
  - `pub struct CliOverrides { pub layout: Option<Layout>, pub cols: Option<usize>, pub theme: Option<Theme> }`
  - `pub struct ConfigSnapshot { pub settings: Settings, pub style: Style, pub generation: u64, pub apps_generation: u64 }`
  - `pub struct ConfigStore`：
    - `pub fn load(overrides: CliOverrides) -> Arc<ConfigStore>`
    - `pub fn from_settings(settings: Settings, overrides: CliOverrides) -> Arc<ConfigStore>`（测试用，不触盘）
    - `pub fn with_loader(...) -> Arc<ConfigStore>`（或 `pub fn replace_for_test(&self, settings: Settings)`，供跨 crate 单测驱动重载）
    - `pub fn maybe_reload(&self) -> bool`（400ms 节流 + `stamp()` 校验 + 锁外读盘 + 仅变化时更新）
    - `pub fn force_reload(&self) -> bool`（立即重载，供 `Controller1::ReloadConfig`）
    - `pub fn generation(&self) -> u64`
    - `pub fn apps_generation(&self) -> u64`
    - `pub fn style(&self) -> Style`
    - `pub fn app_default(&self, program: &str) -> Option<bool>`
    - `pub fn popup_backend(&self) -> PopupBackend`
    - `pub fn settings_snapshot(&self) -> Settings`
- **实现要点**：
  - `style_from(settings: &Settings, overrides: &CliOverrides) -> Style` 统一合成规则：以 `settings` 为底，再用 `overrides` 的 `Some(...)` 项覆盖 `layout` / `cols` / `theme`（并同步 `dark = theme.dark`）。
  - 锁分层：`gate: Mutex<ReloadGate>`（仅护 `stamp` 与 `checked_at`）、`reload_io: Mutex<()>`（串行化磁盘加载）、`inner: RwLock<ConfigSnapshot>`（仅做纯内存读写），三者严格禁止嵌套持锁做 I/O。
  - 新增英文 `snake_case` 单测：
    - `config_store_preserves_cli_overrides_across_reload`
    - `config_store_bumps_apps_gen_only_when_apps_change`
    - `config_store_throttles_maybe_reload_and_allows_force_reload`

##### T1.3：拆分 `cli::parse_cli_overrides` 并在 `main.rs` 构造共享 `Arc<ConfigStore>`
- **目标**：把 CLI 样式覆盖参数解析从 `parse_style` 拆出，使 `main.rs` 能用同一份 `CliOverrides` 构建 `Arc<ConfigStore>` 传给后续 Phase 2 的 Wayland 与 DBus 前端。
- **修改文件**：
  - `xime-rs/src/cli.rs`
  - `xime-rs/src/main.rs`
- **关键函数 / 类型**：
  - `cli.rs`：新增 `pub(crate) fn parse_cli_overrides(args: &[String]) -> config::CliOverrides`；`parse_style(args)` 内部改用 `ConfigStore::load(parse_cli_overrides(args)).style()`（或 `settings + overrides` 合成），保持 `--render-test` / `--ui-probe` / `--osd-probe` / `--dump-theme` 行为 100% 不变。
  - `main.rs`：保留现有前端签名（Phase 2 再切换参数），本任务可顺手补充 `parse_cli_overrides` 单测验证非法 `--popup` / `--popup-cols` 外的正常组合解析。

#### 3. 验收命令与预期结果（在 `xime-rs/` 下执行）

**必须通过**：
```sh
cargo test -p xime-core
cargo test --workspace
cargo check --features embed-data --tests
```
- 预期结果：`xime-core` 秒级全过（含新增 5+ 项 `stamp` / `ConfigStore` 单测）；全 workspace 0 warning 通过。

#### 4. 提交 / 回滚点
- 推荐按 T1.1 → T1.2 → T1.3 逐个提交；Phase 1 完成后打 tag `p2-phase1`。
- 回滚：`git reset --hard p1-complete`。

#### 5. 风险与易错点
- **锁顺序死锁**：若先拿 `inner.read()` 再调 `maybe_reload()` 会导致读写锁重入死锁——`ConfigStore` 内部必须保证 `maybe_reload()` 与所有读访问器互不嵌套调用。
- **跨文件系统 inode 行为**：在极少数虚拟文件系统上 `ino()` 可能恒定，但结合 `mtime_secs + subsec_nanos + len` 仍能可靠覆盖，测试应使用真实 `std::env::temp_dir()` 的临时目录。

---

### Phase 2（P2-2）：全前端 `[apps]` 与候选窗样式无重启热重载

#### 1. 前置条件与依赖
- 必须先完成 **Phase 1（T1.1–T1.3）**。

#### 2. 原子任务清单

##### T2.1：Wayland 前端（`wayland.rs`）接入 `Arc<ConfigStore>`，打通 `[apps]` + 样式双热重载
- **目标**：消除 `Xime.apps` 启动快照与本地 `cfg_stamp`/`cfg_checked` 重复轮询，让 Wayland 前端在切应用与打字时都能实时生效最新 `[apps]` 与外观。
- **修改文件**：
  - `xime-rs/src/wayland.rs`
  - `xime-rs/src/main.rs`
- **关键函数 / 类型**：
  - `Xime` 结构体：移除 `apps: Vec<config::AppRule>`、`cfg_stamp: u64`、`cfg_checked: Option<Instant>`；新增 `config: Arc<config::ConfigStore>` 与 `cfg_gen: u64`；
  - `Xime::new(...)`：去掉 `style: popup::Style` 与 `args: Vec<String>`（若测试仍需 `--test-no-shared-im` 标记，保留 `test_no_shared_im: bool` 或 `args`），新增参数 `config: Arc<config::ConfigStore>`；
  - `Xime::sync_config(&mut self)`（替代原 `maybe_reload_config`）：调 `self.config.maybe_reload()`，若 `self.config.generation() != self.cfg_gen`，更新 `self.cfg_gen` 与 `self.style = self.config.style()`，并调 `SharedSlint::reload(&self.style)`；
  - `Xime::apply_app_mode(&mut self)`（L975）：先调 `self.sync_config()`，规则查询改为 `self.config.app_default(p)`；
  - `Xime::refresh(&mut self)`（L1173）：调 `self.sync_config()`；
  - `make_test_xime()`：使用 `ConfigStore::from_settings(Settings::default(), CliOverrides::default())`（隔离宿主配置文件），并新增单测 `wayland_apply_app_mode_reflects_reloaded_apps_rules`。

##### T2.2：DBus 前端（`fcitx_dbus.rs`）接入 `Arc<ConfigStore>`，实现 `[apps]` 无重绑热重载与 `Controller1::ReloadConfig`
- **目标**：让 DBus 前端的新建 IC 与**已打开的旧 IC** 都能在不重绑任何 D-Bus 对象的情况下即时生效新 `[apps]` 规则，并打通 `Controller1::ReloadConfig`。
- **修改文件**：
  - `xime-rs/src/fcitx_dbus.rs`
  - `xime-rs/src/main.rs`
- **关键函数 / 类型**：
  - `InputMethod`：移除 `apps: Vec<AppRule>`（L568），改持 `config: Arc<ConfigStore>`；`create_input_context` 先 `self.config.maybe_reload()`，用 `self.config.app_default(p)` 与 `self.config.apps_generation()` 创建 `InputContext`；
  - `InputContext`：新增 `config: Arc<ConfigStore>`，内部状态记录 `apps_gen: u64`；新增 `refresh_app_rule_if_needed(&self)`，在 `focus_in()`（L143）和 `process_key_event()`（L261）开头调用：
    - 400ms 节流 `maybe_reload()` → `AtomicU64` 快路径比对 `apps_gen`；
    - 仅当 `apps_gen` 变化时，**锁外**查 `app_mode::get(p).or_else(|| self.config.app_default(p))`，再短锁写回 `st.chinese_override`、`st.apps_gen` 并（若 `st.focused`）同步 `self.global.set_active_override(...)`；
  - `Controller`：新增 `config: Arc<ConfigStore>`，实现 `reload_config(&self)`（L755）调用 `self.config.force_reload()`；
  - `fcitx_dbus::run` / `spawn_in_process` / `run_with_global`：接收 `config: Arc<ConfigStore>`（独立 `run(variant, verbose, config)` 由 `main.rs` 传入同一套 `ConfigStore::load(overrides)`，顺带让独立 `--dbus` 也支持 `--popup`/`--theme` CLI 覆盖！）。
  - 新增英文 `snake_case` 单测：
    - `existing_input_context_picks_up_reloaded_app_rule`
    - `app_mode_memory_still_overrides_reloaded_app_rule`

##### T2.3：`layer_popup.rs` 与 `x11_popup.rs` 接入 `Arc<ConfigStore>` 实现样式实时热重载
- **目标**：彻底消除两个 DBus 自绘候选窗线程的启动 `Style` 快照，复用 `SharedSlint` 每次 `Render` 自带 `style` 的能力实现即时换肤/换布局/换列数。
- **修改文件**：
  - `xime-rs/src/layer_popup.rs`
  - `xime-rs/src/x11_popup.rs`
  - `xime-rs/src/fcitx_dbus.rs`
  - `xime-rs/src/cli.rs`
- **关键函数 / 类型**：
  - `layer_popup::Popup::spawn(config: Arc<ConfigStore>) -> Option<Popup>` + `Popup::spawn_with_style(style: Style)`（包装 `ConfigStore::from_settings` 供 `cli.rs` `--popup-layer-test` 探针）；
  - `x11_popup::Popup::spawn(config: Arc<ConfigStore>) -> Option<Popup>` + `Popup::spawn_with_style(style: Style)`（供 `cli.rs` `--popup-x11-test` 探针）；
  - `layer_popup::Win` 与 `x11_popup::Win`：移除固定字段 `style: Style`，改为 `config: Arc<ConfigStore>`；
  - `Win::show()`：在渲染前调 `self.config.maybe_reload(); let style = self.config.style();` 并传入 `SharedSlint::render` / `render_osd` 与 `Canvas` 回退；
  - `layer_popup` 断线重连 `loop` 直接传 `config.clone()`，重连保持最新样式；
  - `fcitx_dbus::install_popup`：接收 `config: Arc<ConfigStore>`，在 `ConfigStore` 重载检测到 `popup_backend` 变更时打印明确日志「`popup_backend` 已变更，需重启输入法生效」。

##### T2.4：`xime --settings` 保存配置后 best-effort 触发 D-Bus `ReloadConfig`
- **目标**：用户在设置窗口点「保存」或运行 `xime --settings --set ...` 时，无需等 400ms 节流窗口即可通知运行中的 `xime` 立即重载配置。
- **修改文件**：
  - `xime-rs/src/fcitx_dbus.rs`（新增 `pub(crate) fn notify_reload_config()`）
  - `xime-rs/src/settings/mod.rs`（在 `App::save()` L160 与 `set_from_cli()` L225 写盘成功后调用 `crate::fcitx_dbus::notify_reload_config()`）
- **实现要点**：
  - 使用 `futures_lite::future::block_on`（与 `app_name::remote_pushed()` 同模式，零新增依赖），调用 `org.fcitx.Fcitx5` `/controller` `org.fcitx.Fcitx.Controller1.ReloadConfig`；
  - 若需严格 300ms 超时兜底（防止假死总线卡住设置窗保存），在独立短命线程里 fire-and-forget 发送，**绝不阻塞设置页 UI 主循环**，任何错误静默忽略。

#### 3. 验收命令与预期结果（在 `xime-rs/` 下执行）

**必须通过**：
```sh
cargo test --workspace --release
cargo check --features embed-data --tests
cargo build --release
./target/release/xime --settings --print
./target/release/xime --ui-probe /tmp/xime-p2-ui.bmp nihao
```
- 预期结果：
  - `cargo test --workspace --release` 全过（含新增 Wayland / DBus 热重载单测），0 warning；
  - `--settings --print` 与 `--ui-probe` 正常。

**可选（若 Slice 2 独立合入则升级为必须通过）**：
- 启动 `xime --both` 测试实例（`xime-unit-run`）后，用 `xime --settings --set theme=dark` / `layout=vertical` 及修改 `[apps]`，分别在 Wayland 与 XWayland 终端用 `ydotool` 实测候选窗外观与中英默认态不重启即切换并截图确认。

#### 4. 提交 / 回滚点
- 推荐按 `T2.1`、`T2.2`、`T2.3`、`T2.4` 逐项提交；Phase 2 完成后打 tag `p2-phase2`。
- 回滚：`git reset --hard p2-phase1`。

#### 5. 风险与易错点
- **旧 IC 切焦点时丢组字状态**：`InputContext::refresh_app_rule_if_needed` **只更新 `chinese_override` 与 `apps_gen`，绝不可调 `st.reset_all()`**（否则微信每键发 `FocusIn` 时若恰好撞上重载会把用户正在打的拼音抹掉！）。
- **持 `InputContext::inner` 锁读盘或跨 `.await`**：`app_mode::get(p)` 会读 `~/.local/state/xime/app-modes.tsv`，必须先读 `program` 后**释放 `inner` 锁**再查 `app_mode::get` 和 `config.app_default`，查完再拿锁写回。
- **`xime --settings` 保存卡顿**：`notify_reload_config()` 必须在独立后台短线程 fire-and-forget，避免 D-Bus 服务挂起时卡死设置窗 UI。
- **`layer_popup` 重连样式回退**：切勿在 `Popup::spawn` 外先 `let style = config.style();` 再 move 进闭包，必须把 `Arc<ConfigStore>` 本身 move 进线程。

---

### Phase 3（P2-3）：文件侧信道降级与运行时卫生收口

#### 1. 前置条件与依赖
- 独立于 Phase 2（与 Phase 2 文件基本不重叠，仅 `main.rs` 有少量交集）；按顺序在 Phase 2 后执行最干净，也可并行开发。

#### 2. 原子任务清单

##### T3.1：`app_name.rs` 区分本进程持有 `org.xime.Focus` 与跨进程兜底
- **目标**：消除 `--both` 模式下 `window_offset()` 回读陈旧 `xime-focus-window` 文件的隐患，并去掉 KWin 每 2 秒保活推送时的无谓读盘比对。
- **修改文件**：
  - `xime-rs/src/app_name.rs`
- **关键函数 / 类型**：
  - 新增 `static SERVICE_OWNED: AtomicBool = AtomicBool::new(false);`
  - `Cache` 增加 `last_published: Option<Option<(i32, i32)>>`（记录上次已发布给文件的偏移，内存去重）
  - 修改 `serve()`（L221-231）：绑定 `BUS_NAME` 成功后，先 `publish_offset(None)` 清理陈旧文件并置 `SERVICE_OWNED.store(true, Ordering::Release)`；利用轻量 drop guard 在 `serve()` 退出时复位 `false` 并清理文件；
  - 修改 `window_offset()`（L264-269）：
    ```rust
    pub fn window_offset() -> (i32, i32) {
        if let Some(p) = lock().win_pos {
            return p;
        }
        if SERVICE_OWNED.load(Ordering::Acquire) {
            return (0, 0);
        }
        read_published_offset().unwrap_or((0, 0))
    }
    ```
  - 修改 `publish_offset(pos)`：仅当 `pos` 与内存 `last_published` 不同时才执行 `fs::write` / `fs::remove_file`（全程在 `Cache` 锁外执行写盘，先短锁更新 `last_published` 判定是否需写盘）。
  - 新增英文 `snake_case` 单测：
    - `window_offset_ignores_stale_file_when_service_owned`
    - `window_offset_reads_file_fallback_when_service_not_owned`

##### T3.2：`im_state.rs` 与 `session::Global` 优化每键热路径读盘
- **目标**：在保持 `xime-both --status` 与独立 `--dbus`/`--ibus` 完全兼容的前提下，消除单进程 `--both` 每次按键都 `open + read` `$XDG_RUNTIME_DIR/xime-im-state` 的开销。
- **修改文件**：
  - `xime-rs/crates/xime-core/src/im_state.rs`
  - `xime-rs/crates/xime-core/src/session.rs`
- **关键函数 / 类型**：
  - `im_state.rs`：新增 `pub fn stamp() -> u64`（基于 `metadata` 的 mtime 纳秒 + inode + size）与 `pub fn clear()`；
  - `session.rs`：`GlobalInner` 新增 `im_state_stamp: u64` 与 `im_state_checked: Option<Instant>`；
  - `Global::sync_shared_changed(&self)`：
    - 先检查距上次同步是否 `< 500ms`（可配置节流，单测可通过新辅助方法绕过节流）；
    - 锁外调 `im_state::stamp()`，指纹未变直接返回 `None`（不打开文件）；
    - 仅指纹变更时才调 `im_state::read()` 并更新内存 `g.chinese` 与 `g.im_state_stamp`；
    - 同步更新 `Global::toggle()` 与 `Global::set_im()`：锁外 `im_state::write(now)` 后顺手刷新 `g.im_state_stamp = im_state::stamp()`，避免自己刚写完下一次立刻误判外部变更！
  - **执行时确认**：是否还需要在 `--both` 中彻底关闭 `im_state::read`（彻底纯内存，仅写不读）？推荐采用上述「500ms + `stamp()` 节流」，原因：若用户同时在跑独立 `--ibus` 或外部调试脚本改写 `xime-im-state`，仍可半秒内同步，且热路径零 `open/read`；如确认永不跨进程同步，则可直接省掉 `stat`。
  - 新增英文 `snake_case` 单测：
    - `im_state_stamp_changes_on_write_and_clear`
    - `global_sync_skips_unchanged_im_state_after_self_toggle`

#### 3. 验收命令与预期结果（在 `xime-rs/` 下执行）

**必须通过**：
```sh
cargo test -p xime-core
cargo test --workspace --release
```
- 预期结果：全过（含 `app_name` 与 `im_state` / `Global` 新增单测），0 warning；确认 `xime-both --status` 仍能正常读取中英状态。

#### 4. 提交 / 回滚点
- `T3.1` → `T3.2` 分别提交；Phase 3 完成后打 tag `p2-phase3`。
- 回滚：`git reset --hard p2-phase2`。

#### 5. 风险与易错点
- **测试隔离污染全局状态**：`app_name` 单测会修改进程级 `SERVICE_OWNED` 与 `Cache`，测试结束务必复位 `SERVICE_OWNED` 与 `FocusService.clear_active_app()`，避免与同模块 `push_wins_over_local_queries` 并行互相干扰（建议用独立纯函数 `window_offset_with(mem_pos, service_owned, file_reader)` 测分支逻辑，零全局竞态）。
- **自己写完 `im_state` 导致 Wayland 误清组字**：若 `toggle()` 写完 `xime-im-state` 后未更新 `im_state_stamp`，另一前端紧接着 `sync_shared_changed()` 虽然看到 `g.chinese == zh` 会返回 `None`，但仍会多做一次无谓 `read()`；写盘后刷新 `im_state_stamp` 可一次杜绝。

---

### Phase 4（P2-4）：KDE `xime-switch fcitx5` 清理时序、看门狗自退与文档发布

#### 1. 前置条件与依赖
- 独立于 Phase 2 / Phase 3（仅改 `packaging/` 与 `README`）；建议在 Phase 1–3 完成后作为收口阶段统一验收发布。

#### 2. 原子任务清单

##### T4.1：`packaging/xime-both` 看门狗每轮复核 `kwinrc` 并自退
- **目标**：切回 `fcitx5` 后，即便用户未手动停 `xime-both`，看门狗也在 5 秒内感知 `kwinrc` 不再指向 xime 并自动退出，绝不反噬 KWin VirtualKeyboard。
- **修改文件**：
  - `xime-rs/packaging/xime-both`
- **关键改动点**：
  - `kwin_seat_watchdog()`（L198-211）循环顶部 `sleep 5` 之后，立即检查：
    ```sh
    if ! kde_im_entry_is_xime; then
        say "kwinrc InputMethod 已不再指向 xime，看门狗退出"
        pidfile_clear
        exit 0
    fi
    ```
  - 核对 POSIX `sh`（`dash`）兼容性，禁止 bashism。

##### T4.2：修复 `packaging/xime-switch` 的 `kde_switch fcitx5` 清理时序（保留 KDE 两段式切换）
- **目标**：切回 `fcitx5` 时彻底清除用户级 `org.fcitx.Fcitx5.service`、停掉 `xime` 看门狗与残留进程，避免 D-Bus 激活把 `xime-both --dbus-only` 拉回来抢走服务名；同时保留 KWin 6.6 验证过的两段式重载机制。
- **修改文件**：
  - `xime-rs/packaging/xime-switch`
- **关键改动点（`kde_switch()` L346-398）**：
  - 拆出可复用的轻量清理函数 `cleanup_xime_kde()`：
    1. 若 `systemd_ready && unit_installed "$XIME_UNIT"`，停用并停止 `xime.service`；
    2. 终止 `xime_both_pids`（看门狗）；
    3. `rm -f "$DBUS_SERVICE"` 移除用户级 `org.fcitx.Fcitx5.service`。
  - 当 `target = fcitx5` 时：
    1. 先执行 `cleanup_xime_kde`；
    2. 执行两段式 KWin 切换：
       - **执行时确认**：实测 KWin 6.6 在 `target = fcitx5` 时，第一段 `kde_write_im ""`（空串卸载）→ `sleep 1` → `kde_write_im "$im"` 是否稳定触发加载 `fcitx5`；
       - 若 KWin 6.6 要求第一段必须是非空 `.desktop` 才触发变更，保留 `other=$(kde_xime_desktop)`，但**在写入目标 `$im` 前后再次 `rm -f "$DBUS_SERVICE"`**，并在 `sleep` 后若仍有残留 `xime` 进程则 `pkill -x xime` 等其退出，确保 `org.fcitx.Fcitx5` 干净交给 `fcitx5`！
    3. 等 `fcitx5` 起来后，额外校验 `busctl --user list` 中 `org.fcitx.Fcitx5` 持有者是否为 `fcitx5` 并打印明确结果。
  - 当 `target = xime` 时：
    - 完整保留原有的「`other=$(fcitx_desktop)` → `sleep 2` → `im=$(kde_xime_desktop)`」两段式切换，不动既有已验证逻辑；
    - 补充校验切换完成后 `xime-both --status` / `org.fcitx.Fcitx5` 由 `xime` 持有。
  - 核对 `packaging/xime-install` 确认 `xime-switch` 与 `xime-both` 均在安装脚本列表内（已核实 L117：`for s in xime-setup xime-switch xime-both xime-reconnect-shell` 已完整包含）。

##### T4.3：更新文档、版本抬位建议与最终全链路验收
- **目标**：对齐文档中关于热重载与 KDE 切换的说明，按项目约定完成版本检查与打包回归。
- **修改文件**：
  - `README.md`
  - `xime-rs/README.md`
  - （**执行时确认**）若随 P2 发布 `0.6.0`，用 `sh scripts/bump-version.sh --minor` 同步更新 `xime-rs/Cargo.toml` 与 `xime-rs/Cargo.lock`。
- **文档更新要点**：
  - 说明 `[apps]` 规则与候选窗外观（布局/列数/主题/颜色/度量）在 Wayland 与 DBus 前端均已支持无重启热重载（含已打开窗口），`xime --settings` 保存即刻生效；仅 `popup_backend` 切换仍需重启输入法。
  - 更新 `xime-switch` 在 KDE 切回 `fcitx5` 时的自动清理说明。

#### 3. 验收命令与预期结果（在 `xime-rs/` 下执行）

**必须通过（脚本、测试、打包）**：
```sh
sh -n packaging/xime-both packaging/xime-switch packaging/xime-install packaging/xime-reconnect-shell packaging/xime-setup packaging/xime-compat build.sh
cargo test --workspace --release
cargo test -p xime-core
cargo test -p xime-wl
cargo check --features embed-data --tests
./build.sh
ls -lh target/release/xime dist/
./target/release/xime --query nihao
./target/release/xime --bench
./target/release/xime --check
sh packaging/xime-both --status
```
- 预期结果：
  - 所有脚本 `sh -n` 退出码 0；
  - `cargo test --workspace --release` 全过（预期 ≥ 188 项），0 warning；
  - `./build.sh` 成功产出 `.deb` 与 Arch 包，二进制保持 ~9.7–11 MB 量级（未误开 `embed-data`）。

#### 4. 提交 / 回滚点
- `T4.1` → `T4.2` → `T4.3` 分别提交；全量真机验收通过后打 tag `p2-complete`。
- 回滚：若 KDE 切换脚本发现时序问题，可单独 `git revert` T4.2，不影响 Phase 1–3 热重载与侧信道收口。

#### 5. 风险与易错点
- **KDE 两段式切换占位陷阱**：切 `fcitx5` 时把 `xime.desktop` 当第一段占位会让 KWin 拉起 `xime-both` 重写 `$DBUS_SERVICE`，务必按 T4.2 实测并确保 `$DBUS_SERVICE` 最终不存在。
- **`xime-switch` 跨目录旧副本**：验收前先跑 `sh packaging/xime-install --no-build`，确保 `~/.local/bin/{xime,xime-both,xime-switch}` 与本次构建一致。

---

## 五、并行 / 串行依赖图与最小可合并切片

### 5.1 并行 / 串行依赖图

```mermaid
flowchart TD
    PRE["执行前检查（确认 p1-complete 基线 + 177 tests 全绿）"]

    subgraph P21["Phase 1 (P2-1): ConfigStore 配置底座"]
        T11["T1.1 高精度 config::stamp() + 单测"]
        T12["T1.2 ConfigStore + CliOverrides + 单测"]
        T13["T1.3 cli::parse_cli_overrides + main.rs 接线"]
        T11 --> T12 --> T13
    end

    subgraph P22["Phase 2 (P2-2): 全前端热重载"]
        T21["T2.1 wayland.rs 接入 ConfigStore（[apps]+样式）"]
        T22["T2.2 fcitx_dbus.rs 接入 ConfigStore（新旧 IC + ReloadConfig）"]
        T23["T2.3 layer_popup + x11_popup 接入 ConfigStore"]
        T24["T2.4 settings 保存后异步通知 ReloadConfig"]
        T22 --> T23
        T22 --> T24
    end

    subgraph P23["Phase 3 (P2-3): 侧信道降级收口"]
        T31["T3.1 app_name.rs SERVICE_OWNED + 去重写盘"]
        T32["T3.2 im_state.rs stamp + Global 读盘节流"]
    end

    subgraph P24["Phase 4 (P2-4): KDE 切换修复与发布"]
        T41["T4.1 xime-both 看门狗复核 kwinrc 自退"]
        T42["T4.2 xime-switch kde_switch fcitx5 清理时序"]
        T43["T4.3 README 更新 + 打包 + 真机截图验收"]
        T41 --> T43
        T42 --> T43
    end

    PRE --> T11
    PRE --> T31
    PRE --> T32
    PRE --> T41
    PRE --> T42
    T13 --> T21
    T13 --> T22
    T21 --> T43
    T23 --> T43
    T24 --> T43
    T31 --> T43
    T32 --> T43
```

**可并行组说明**：
- **组 A（跨 Phase 并行）**：Phase 3（`T3.1` `app_name.rs`、`T3.2` `im_state.rs`/`session.rs`）与 Phase 4 脚本任务（`T4.1` `xime-both`、`T4.2` `xime-switch`）完全不依赖 `ConfigStore`，可与 Phase 1/2 独立并行推进。
- **组 B（Phase 2 内并行）**：`T1.3` 完成后，`T2.1`（`wayland.rs`）与 `T2.2`（`fcitx_dbus.rs`）可并行；`T2.2` 完成后，`T2.3`（`layer_popup`/`x11_popup`）与 `T2.4`（`settings/mod.rs`）可并行。

### 5.2 最小可合并切片（独立 PR 建议）

| 切片 | 涵盖任务 | 独立合入价值 | 风险等级 |
|---|---|---|---|
| **Slice 1（PR 1）** | `T1.1–T1.3` | 落地高精度 `stamp()` 与 `ConfigStore` 底座，零对外行为变更 | 极低 |
| **Slice 2（PR 2）** | `T2.1–T2.4` | 全前端 `[apps]` 与候选窗样式无重启热重载 + 设置页保存即刻生效 | 中（需 Wayland + XWayland 真机截图验收） |
| **Slice 3（PR 3）** | `T3.1–T3.2` | 消除 `--both` 下陈旧 `xime-focus-window` 误读与每键 `im_state` 读盘 | 低 |
| **Slice 4（PR 4）** | `T4.1–T4.3` | 修复 KDE `xime-switch fcitx5` 清理时序与看门狗自退 + 更新文档与 `0.6.0` 发布 | 中（需实测 KDE 双向切换） |

---

## 六、真机验收步骤（严格遵守 MEMORY.md 验证纪律）

> **纪律提醒**：
> - 所有 GUI 进程一律用 `~/.local/bin/xime-unit-run <name> <cmd...>` 启动（沙箱 `/dev/shm` 与宿主隔离，直接起 GUI 会静默无画面）；
> - 任何改动必须「**真实按键注入 + 截图**」验收，不接受仅靠日志或 D-Bus 直调伪造输入；
> - 按键通道使用 `export YDOTOOL_SOCKET=/run/user/1000/.ydotool_socket` + `ydotool type` / `ydotool key`（本机指针注入坐标不准，**不要用自动点击测控件**）；
> - 测试窗口必须使用不透明深色终端：`konsole --separate --profile xime-keytest -p tabtitle=KEYTEST`，截图用 `spectacle -b -n -d 1 -o <file>.png` 并用 `convert <file>.png -crop ... -resize 200%` 放大读候选条。

### 6.1 安装并重启至待测单进程 `xime --both`
1. 备份用户当前 `~/.config/xime/config.ini` 与 `~/.local/state/xime/app-modes.tsv`（验收后还原）。
2. 执行 `sh xime-rs/packaging/xime-install --no-build` 同步最新二进制与脚本到 `~/.local/bin`。
3. 按 KDE 两段式切回测试版 xime（或由用户确认后执行 `xime-switch fcitx5` → `xime-switch xime`），检查 `xime-both --status` 确认**单个 `xime --both` 进程**同时持有 Wayland 席位、`org.fcitx.Fcitx5` 与 `org.xime.Focus`。

### 6.2 场景 A：Wayland 路径外观 + `[apps]` 无重启热重载
1. 记录当前 `xime --both` 的 PID：`PID_BEFORE=$(pgrep -x xime)`。
2. 用 `xime-unit-run` 启 Wayland 深色终端 `konsole --separate --profile xime-keytest -p tabtitle=KEYTEST-WL`（不设 `QT_IM_MODULE`）。
3. 注入 `ydotool type 'nihao'`，截图 `/tmp/p2-wl-before.png`，确认默认主题/横排布局候选条正常显示并按 `Esc` 清除。
4. **不重启 `xime`**，执行：
   `xime --settings --set theme=dark --set layout=vertical`
5. 立刻再次注入 `ydotool type 'nihao'`，截图 `/tmp/p2-wl-after-style.png` 并放大肉眼确认：候选窗**立刻变为深色竖排**，且 `pgrep -x xime` 仍为 `$PID_BEFORE`。
6. 清空应用记忆 `xime --clear-app-modes`，执行 `xime --settings --set apps=konsole:en`，切焦再回到 `KEYTEST-WL`（或新开一个 Wayland Konsole），注入 `ydotool type 'nihao'`，截图 `/tmp/p2-wl-after-apps.png` 确认直接输出英文 `nihao`（无中文候选条）。

### 6.3 场景 B：XWayland / DBus 路径外观 + 已打开旧窗口 `[apps]` 无重启热重载
1. 用 `xime-unit-run` 起一个强制走 fcitx5 DBus 前端的深色终端：
   `env QT_QPA_PLATFORM=xcb QT_IM_MODULE=fcitx konsole --separate --profile xime-keytest -p tabtitle=KEYTEST-X11`
   （**保持该窗口打开不重启**，同时验证已存在 `InputContext` 的热更新）。
2. 先设置 `xime --settings --set theme=light --set layout=horizontal --set apps=konsole:zh` 并 `xime --clear-app-modes`，聚焦 `KEYTEST-X11`，注入 `ydotool type 'nihao'`，截图 `/tmp/p2-x11-before.png`，确认浅色横排候选窗出现在光标正下方（无标题栏偏移，验证 `app_name::window_offset()` 正常）且打出中文。按 `Esc` 取消组字。
3. **既不重启 `xime`，也不重启 `KEYTEST-X11`**：执行：
   `xime --settings --set theme=dark --set layout=grid --set cols=3`
4. 立即在同一个 `KEYTEST-X11` 窗口注入 `ydotool type 'nihao'`，截图 `/tmp/p2-x11-after-style.png` 并放大肉眼确认：**DBus 自绘候选窗（layer_popup / x11_popup）立刻变为深色 3 列网格**！按 `Esc` 取消。
5. **仍不重启 `KEYTEST-X11`**：执行 `xime --clear-app-modes && xime --settings --set apps=konsole:en`，重新聚焦 `KEYTEST-X11` 并注入 `ydotool type 'nihao'`，截图 `/tmp/p2-x11-after-apps.png` 确认直接输入英文 `nihao`（验证已打开旧 `InputContext` 的 `apps_gen` 刷新生效），且 `pgrep -x xime` 全程保持为 `$PID_BEFORE`。

### 6.4 场景 C：KDE `xime-switch fcitx5` 双向切换与清理时序验收
> **注意**：切换会话输入法会影响用户桌面当前输入法，执行前须先征得用户同意或明确告知；切换期间保留 KDE「占位 desktop → 目标 desktop」两段式切换机制，切勿省略 `sleep` 等待 KWin 卸载旧进程。

1. 在 `xime` 运行态执行 `xime-switch fcitx5`：
   - 核对 `~/.local/share/dbus-1/services/org.fcitx.Fcitx5.service` **已被移除**；
   - 核对 `pgrep -x xime` 与 `pgrep -x xime-both` 均为空；
   - 核对 `busctl --user list | grep org.fcitx.Fcitx5` 持有者为 **`fcitx5`**（不是 `xime`）；
   - 等待 35 秒（超过看门狗 30 秒周期）再次核对，确认 KWin VirtualKeyboard 未被误翻、`fcitx5` 仍稳定持有服务名。
2. 执行 `xime-switch xime` 切回 `xime`：
   - 核对单个 `xime --both` 进程重新持有 Wayland 席位与 `org.fcitx.Fcitx5`，在测试终端注入 `ydotool type 'nihao'` + `ydotool key 28:1 28:0` 确认恢复正常上屏。
3. 清理所有测试 Konsole 窗口，还原备份的 `config.ini` 与 `app-modes.tsv`。

---

## 七、版本与发布建议

按 [`.workbuddy/memory/MEMORY.md`](../../.workbuddy/memory/MEMORY.md) 版本号约定（「有功能层面的更新就抬 minor，不是一律 +1 patch」）：

- **建议版本号**：`0.5.0` → **`0.6.0`**（P2 带来用户直接可感知的全前端 `[apps]` 与候选窗样式无重启热重载 + 设置页保存即生效）。
- **抬位方式**：**不要手改 `Cargo.toml`**，在 P2 全部验收通过后于 `xime-rs/` 执行：
  ```sh
  sh scripts/bump-version.sh --minor
  ./build.sh
  ```
  并将同步更新的 `xime-rs/Cargo.toml` 与 `xime-rs/Cargo.lock` 一并提交（tag `p2-complete`）。
- 若 P2 拆分成多个独立 PR 陆续合入，前 3 个切片可保持 `0.5.0` 开发态，待 Slice 4 全部完成并过真机验收后统一抬位至 `0.6.0`。

---

## 八、执行前检查清单与「待执行时确认」清单

### 8.1 执行前检查清单（开工 Phase 1 前逐项核对）

- [ ] **1. 基线干净**：在仓库根目录执行 `git status -sb` 与 `git log -n 2 --oneline`，确认 `HEAD` 为 `fb232b5`（`tag: p1-complete`）且工作区无未提交源码改动。
- [ ] **2. P1 基线单测全绿**：在 `xime-rs/` 执行 `cargo test --workspace --release`（预期 177 passed, 0 warning）与 `cargo check --features embed-data --tests`。
- [ ] **3. 本机验证工具就位**：确认 `~/.local/bin/xime-unit-run`、`/run/user/1000/.ydotool_socket`、`ydotool`、`spectacle`、`convert`、`~/.local/share/konsole/xime-keytest.profile` 均可用。
- [ ] **4. 编码与冻结纪律**：所有新增函数名/测试名一律英文 `snake_case`；绝不碰 `wayland-ime/`；`xime-rs/Cargo.toml` 切勿在 `[package]` 之前添加含 `version =` 的表。
- [ ] **5. 备份用户配置文件**：执行真机验收前备份 `~/.config/xime/config.ini` 与 `~/.local/state/xime/app-modes.tsv`。

### 8.2 「待执行时确认」清单（不要靠猜，执行到对应任务时核实）

1. **[T2.2] 清空记忆（`app_mode::clear()`）是否触发已打开 DBus IC 同步**：若希望用户点「清空记忆」后不改 `config.ini` 也能让已打开窗口立即回到 `[apps]` 规则，可将 `app-modes.tsv` 的 `stamp` 一并纳入 `apps_gen` 判定；执行 T2.2 时确认是否纳入（推荐纳入，仅多 1 次 `stat`）。
2. **[T3.2] `--both` 下 `im_state::read` 策略选择**：采用「500ms + `stamp()` 节流同步（保留与独立 `--ibus` / 外部工具兼容，推荐）」还是「`--both` 模式彻底关闭读盘只写不读」；执行 T3.2 时确认。
3. **[T3.2] 启动时是否清理陈旧 `xime-im-state`**：默认建议保留（重启输入法保留上次中英态），仅做热路径读盘节流；执行时确认用户是否偏好每次冷启动强制回到默认中文。
4. **[T4.2] KWin 6.6 切回 `fcitx5` 时的第一段占位值**：实测 `kde_write_im ""`（空串卸载）→ `sleep 1` → `kde_write_im "$fcitx_desktop"` 在本机 KWin 6.6.7 是否能稳定触发重载并避免重新拉起 `xime-both`；若 KWin 忽略空串，则保留两段式 `.desktop` 切换并在第二段前后双重清理 `$DBUS_SERVICE` 与残留 `xime` 进程。
5. **[T4.3] 是否随 P2 合并立即发版 `0.6.0`**：全部验收通过后确认是否立即执行 `bump-version.sh --minor` 并产出 `0.6.0` deb / Arch 包。

---

## 九、P1 文档与现实源码不符清单（勘误备忘）

在为 P2 抽查当前 `fb232b5` 源码时，核对出以下 P1 规划文档与已落地源码的差异（P2 规划均已以真实源码为准，本表仅供后续查阅与可选文档回修）：

| # | 文档位置 | 文档原描述 | 当前源码现实（`fb232b5`） | 建议修正 |
|---|---|---|---|---|
| 1 | [`p1-architecture-plan.md` §1.1/§1.2/§2.3](./p1-architecture-plan.md) | 链接指向 `../xime-rs/src/{engine,session,data,im_state,config}.rs` | P1 已将这 18 个核心模块迁至 `xime-rs/crates/xime-core/src/*.rs`，原 `src/` 路径链接已失效 | 查阅时以 `crates/xime-core/src/` 为准（P2 若顺手整理文档可统一更新相对链接） |
| 2 | [`p1-architecture-plan.md` §2.2 第 3 条](./p1-architecture-plan.md) | 称 `settings/window.rs` 移除 `Win::ensure_buffer` | P1 前实际方法名为 `Win::ensure_buf`（现已迁移为 `xime_wl::ShmBuffer::ensure`） | 历史文档注记，无需改代码 |
| 3 | [`p1-architecture-plan.md` §3.2](./p1-architecture-plan.md) | 称 `SharedSlint` RPC 含 `style: Option<Style>`、`SetScale { scale, reply }` 与 `Reload { style, reply }` | 实际落地 [`xime-rs/src/ui_slint.rs:741-758`](../../xime-rs/src/ui_slint.rs) 采用了更优无竞态方案：`Render` / `RenderOsd` 必带 `style: Style`，无独立 `SetScale` RPC，`Reload { style }` 为单向无 `reply` 预热 | P2 的 popup 样式热重载直接复用实际 `SharedSlint::render(..., &style)` 签名 |
| 4 | [`p1-architecture-plan.md` §5.1](./p1-architecture-plan.md) | 预计 `packaging/xime-both` 压到「~150 行以内」 | 实际落地 [`xime-rs/packaging/xime-both`](../../xime-rs/packaging/xime-both) 为 **291 行**（保留了完整 KDE 看门狗、跨 namespace `dbus_name_owned` 与详尽注释） | 以 291 行现状为基线修改（T4.1） |
| 5 | [`p1-architecture-plan.md` §4.3 第 2 条](./p1-architecture-plan.md) | 称 `fcitx_dbus.rs` 丢名退出在第 882-885 行 | P1 改动后实际位置在 [`xime-rs/src/fcitx_dbus.rs:937-947`](../../xime-rs/src/fcitx_dbus.rs)（`run_with_global` 内） | P2 改动以最新行号为准 |
| 6 | [`p1-execution-plan.md` T4.3](./p1-execution-plan.md) | 建议 DBus 后台线程命名为 `xime-fcitx-dbus` | 实际代码 [`xime-rs/src/fcitx_dbus.rs:842`](../../xime-rs/src/fcitx_dbus.rs) 线程名为 **`xime-dbus`** | 日志/排障时认 `xime-dbus` |
| 7 | [`p1-execution-plan.md` T2.3](./p1-execution-plan.md) | 建议 `main.rs` 桥接全部 18 个 `xime_core` 模块 | 实际 [`xime-rs/src/main.rs:14-17`](../../xime-rs/src/main.rs) 桥接了 15 个主包用到的模块（未桥接仅 `xime-core` 内部用的 `fuzzy`、`im_state`、`ngram`，`xime-core/src/lib.rs` 仍导出全部 18 个） | P2 若主包需调 `im_state::clear()`，通过 `xime_core::im_state` 或在 `main.rs` 补桥接即可 |
| 8 | [`p1-execution-plan.md` 附录第 1 条](./p1-execution-plan.md) | 仅提到 `fcitx_dbus.rs:565` 的 `[apps]` 规则需重启 | 实际源码中 [`xime-rs/src/wayland.rs:133, 251, 1145-1167`](../../xime-rs/src/wayland.rs) 的 `Xime.apps` **同样是启动快照**，`maybe_reload_config` 从未重载 `[apps]` | 已在 P2 **T2.1** 与 **T2.2** 双端同步根治 |
