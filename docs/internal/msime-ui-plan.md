# xime 复刻 MSIME UI 架构与可执行任务计划

> **状态**：待执行（架构设计完成，交由 CodeBuddy 按 Phase 1–4 实施）
> **前置基线**：分支 `skyitachi/replicate-msime-ui`，commit `930efde`（`cargo test --workspace` 247 项全过）
> **编排角色**：AGY（架构设计、任务编排与阶段验收） / CodeBuddy（代码实现与测试验证）
> **参考上游**：[`metasequoiaime/msime`](https://github.com/metasequoiaime/msime)（`shared/candidate/CandidateChromeMetrics.h`、`crates/client-services/src/skin/theme.rs`、`packages/ui/src/theme/theme-catalog.json`、`platforms/linux/src/candidates/NativeCanvasChrome.h`、`platforms/linux/src/candidates/CandidateFcitxTheme.h`、`platforms/linux/src/overlay/ModeBadgeStyle.h`、`docs/skin-packages.md`）
> **日期**：2026-12-18

---

## 一、目标与范围

本次在保持 xime **纯 Rust、极简依赖（`xime-core` 零新增 crate，不引入 `toml` / `serde`）** 与现有多前端架构（Wayland `input-method-v2/v1`、`layer_popup`、`x11_popup`、`SharedSlint`、`ConfigStore` 热重载）的前提下，复刻 MSIME 的核心桌面 UI 质感与能力：

| 编号 | 模块 | 纳入内容 | 明确不做 / 边界 |
|---|---|---|---|
| **M1** | 内置主题与色槽体系 | 扩展 `Colors` 完整色槽（独立 `number`/`sel_bg`/`sel_number`/`preedit`/`preedit_caret`/`selected_bar`）；新增 `system`（自动跟随桌面明暗）+ 5 套 MSIME 内置调色板（`shuishan`/`light`/`paper`/`night`/`ink`）并保留 `dark` 兼容；扩展 `Metrics` 与显示开关 | 不破坏已有 `fcitx5` 主题导入与旧 `config.ini` 兼容 |
| **M2** | MSIME `skin.toml` 皮肤包 | 纯 Rust 零依赖 `skin.toml` 解析器与目录扫描（`$XDG_CONFIG_HOME/xime/skins/<id>/skin.toml`）；支持 CSS 颜色（`#RGB`/`#RGBA`/`#RRGGBB`/`#RRGGBBAA`/`rgb()`/`rgba()`/`transparent`）、`base` 继承、WCAG 选中前景色推导、`[candidate_window]` 几何、`[candidate.light|dark]` 色槽；支持 `--theme skin:<id>` 与直接路径 | 暂不实现图片解码（背景图、顶带装饰图、九宫格 `canvas`、APNG 动效）——缺图字段安全忽略不报错 |
| **M3** | 候选窗本体 + 首行 + 外阴影 + OSD | 新增 `CandidateFrame` 打通 Wayland / `layer_popup` / `x11_popup` / `fcitx_dbus` / `cli`；重构 `ui/candidate.slint` 实现 MSIME 卡片几何（10px 圆角、4px 内边距、1px 边框、6px 行圆角）、首行（26px 高：强调色半粗体拼音 + 1.5px 光标 + 右侧 `1 / N ‹ ›`，可配置开关，同时保留应用内联 preedit）、无点 0.8× 弱化序号、可选 3px 左侧竖条、卡片风 OSD（32px 高 / 8px 圆角）；在 `ui_slint.rs` 增加解析圆角 SDF 高斯外阴影与定位补偿 | 不改动冻结目录 `wayland-ime/`；不把 `Settings` 窗口重做成网页版，仅按需接入新选项 |
| **M4** | CLI、设置项接入与视觉验收 | `--list-themes` 列出内置/skin.toml/fcitx5、`--dump-theme` 打印完整色槽与开关、`--ui-probe`/`--osd-probe` 走 `CandidateFrame`；`settings/schema.rs` & `model.rs` 接入新主题与首行/竖条/阴影/字号项；补充单测与离屏 PNG/BMP 验收图 | 不在主包 `#[test]` 中调用真实 `SlintUi::new()` / `SharedSlint::get()`（避免与 `settings/view_slint.rs` 争抢进程级 `set_platform`） |

---

## 二、现状源码核实与关键陷阱（执行必读）

以下事实均已对照 `930efde` 源码核实，实施时必须遵守：

1. **`layer_popup.rs` 与 `x11_popup.rs` 目前丢失了 `preedit` 与翻页信息**：
   - [`xime-rs/src/layer_popup.rs:659`](../../xime-rs/src/layer_popup.rs#L659) 和 [`xime-rs/src/x11_popup.rs:328`](../../xime-rs/src/x11_popup.rs#L328) 目前写死了 `ui.render(shown, false, false, ...)`，且 [`session.rs:102`](../../xime-rs/crates/xime-core/src/session.rs#L102) 的 `PopupSink::show` 只传 `(rect, cands, sel, mode)`。
   - 必须通过 `CandidateFrame` 贯通 `session::Snapshot` → `fcitx_dbus::push_ui_client` → `PopupSink` → `layer_popup` / `x11_popup` → `SharedSlint`，同时 `wayland.rs::popup_update` 也走同一套 `CandidateFrame`。
2. **`ui_slint.rs` 把序号色写死成了正文色，且候选选中项写死为 `i == 0`**：
   - [`xime-rs/src/ui_slint.rs:247`](../../xime-rs/src/ui_slint.rs#L247) 目前写的是 `theme.set_hint(to_slint_color(c.text))`；[`candidate.slint:198,236,277`](../../xime-rs/ui/candidate.slint#L198) 写死了 `selected: i == 0`。
   - 改造后序号色必须绑定独立的 `Theme.number` / `Theme.sel-number`，选中态绑定 `in property <int> selected: 0;`。
3. **颜色字节序陷阱（fcitx5 vs MSIME CSS）**：
   - `xime-core/src/config.rs:236` 的 `parse_color` 遵循 Qt/fcitx5 约定：`#AARRGGBB`（**alpha 在前**）。
   - MSIME `skin.toml` 与 CSS 约定是 `#RRGGBBAA` / `#RGBA`（**alpha 在后**），且支持 `rgb()`/`rgba()`/`transparent`。
   - **严禁修改既有 `config::parse_color` 的 8 位 hex 语义**（`config::tests::color_three_formats` 依赖它）；在 `skin.rs` 中独立提供 `parse_css_color`，并在 `xime-core` 内统一转成预乘 ARGB8888 `u32`（`crate::render::argb(a, r, g, b)`）。
4. **Slint 渲染器单测 `set_platform` 冲突纪律**：
   - `xime-rs/src/settings/view_slint.rs` 的单测会在主包测试进程中调用 `slint::platform::set_platform()`。
   - **严禁在 `ui_slint.rs` 的 `#[test]` 里调用真实 `SlintUi::new()` 或 `SharedSlint::get()`**；`ui_slint.rs` 的阴影后处理、尺寸估算、样式映射必须写成纯函数或通过已有 `MockBackend` 测试，真实 Slint 渲染由 `--ui-probe` / `--osd-probe` 进程外命令验证。
5. **阴影与窗口定位偏移**：
   - 给候选窗加外阴影后，输出像素缓冲四周会多出 `ShadowInsets { left, top, right, bottom }` 透明阴影带。
   - 若 `layer_popup` / `x11_popup` 不补偿 `(shadow_left, shadow_top)`，卡片本体会相对光标向右多偏 ~10px、向下多偏 ~6px。因此 `SharedSlint::render` / `SlintUi` 应明确返回或计算 `ShadowInsets`（按 `scale` 缩放的逻辑像素），让 `layer_popup` 和 `x11_popup` 在摆放窗口坐标时减去 `(shadow_left, shadow_top)`（再 clamp 到屏幕范围）。
6. **`settings.slint` 分段控件宽度陷阱**：
   - [`xime-rs/ui/settings.slint:182`](../../xime-rs/ui/settings.slint#L182) 的 `Segmented` 控件目前是 `width: Math.max(96px, options.length * 72px + 4px);`。如果 `THEMES` 扩展到 6 个选项，`6 * 72 + 4 = 436px` 在默认 720px 窗口会撑破右侧设置行！Phase 4 接入多主题选项时必须调整 `Segmented` 宽度策略（例如 `options.length > 4` 时按每格 `52px` 计算或改为自适应收缩）。
7. **冻结目录与编码约定**：
   - `wayland-ime/`（C 版本）**严格冻结，禁止任何修改**。
   - 新增函数名、测试函数名一律使用英文 `snake_case`，注释与报错文案使用中文。
   - 保持 `xime-rs/Cargo.toml` 的 `[workspace]` 不含 `[workspace.package]` version 字段（打包脚本靠第一个 `version =` 取主包版本）。

---

## 三、架构设计

### 3.1 色槽模型与内置主题表（`xime-core/src/popup.rs` & `config.rs`）

#### 完整 `Colors` 结构（全字段为预乘 ARGB8888 `u32`）

```rust
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Colors {
    pub bg: u32,            // 卡片底色 surface
    pub border: u32,        // 1px 细描边
    pub text: u32,          // 未选中候选正文
    pub number: u32,        // 未选中候选序号（独立次要色）
    pub accent: u32,        // 主题强调色（光标、拼音默认色、竖条默认色）
    pub sel_bg: u32,        // 选中项填充底（可实心，也可 14% 透明强调色）
    pub sel_text: u32,      // 选中项正文
    pub sel_number: u32,    // 选中项序号
    pub preedit: u32,       // 首行拼音文字色（默认 = accent）
    pub preedit_caret: u32, // 首行光标竖线色（默认 = accent）
    pub selected_bar: u32,  // 选中项左侧 3px 竖条色（默认 = accent）
}
```

#### MSIME 内置调色板（逐色对照 `theme-catalog.json` 与 `CandidatePalette.h`）

| 主题 ID | 展示名 | 明暗 | `bg` | `border` | `text` | `number` | `accent` | `sel_bg` | `sel_text` | `sel_number` |
|---|---|---|---|---|---|---|---|---|---|---|
| `system`（浅） | 跟随系统 | light | `#FFFFFF` (α=247) | `#000000` (α=31) | `#1D1D1F` | `#6E6E73` | `#2C7A4B` | `#2C7A4B` (α=255) | `#FFFFFF` | `#FFFFFF` (α=209) |
| `system`（深） | 跟随系统 | dark | `#28282A` (α=247) | `#FFFFFF` (α=31) | `#F5F5F7` | `#98989D` | `#5FBF84` | `#17783F` (α=255) | `#FFFFFF` | `#FFFFFF` (α=209) |
| `shuishan` | 水杉 | dark | `#2A2B27` | `#FFFFFF` (α=26) | `#FFFFFF` | `#9FB5A3` | `#7FE08E` | `#7FE08E` (α=36) | `#7FE08E` | `#9FB5A3` |
| `light` | 浅色 | light | `#FFFFFF` | `#000000` (α=31) | `#1A1A1A` | `#6A6F76` | `#005FB8` | `#005FB8` (α=36) | `#005FB8` | `#6A6F76` |
| `paper` | 纸白 | light | `#F7F5F0` | `#000000` (α=31) | `#1A1E1B` | `#6E6A5E` | `#2C7A4B` | `#2C7A4B` (α=36) | `#2C7A4B` | `#6E6A5E` |
| `night` | 夜青 | dark | `#16262F` | `#FFFFFF` (α=26) | `#E6F1F4` | `#86A6B0` | `#4FD1C5` | `#4FD1C5` (α=36) | `#4FD1C5` | `#86A6B0` |
| `ink` | 墨 | dark | `#1A1A1A` | `#FFFFFF` (α=26) | `#9A9A9A` | `#9A9A9A` | `#FFFFFF` | `#FFFFFF` (α=36) | `#FFFFFF` | `#9A9A9A` |

说明：
- `dark` 保留为内置主题别名（固定深色，色值对齐 `system(dark)`，确保既有 `--theme dark` / `theme = dark` 及测试 100% 通过）。
- `system` 的深浅自动探测函数 `config::detect_system_dark() -> bool` 放在 `xime-core/src/config.rs`：按 `XIME_DARK`（`1/true/dark` 或 `0/false/light`，便于单测与手动覆盖）→ GNOME `gsettings` (`color-scheme`) → KDE `~/.config/kdeglobals` (`[Colors:Window] BackgroundNormal` 亮度 `< 128`) → GTK `gtk-4.0`/`gtk-3.0` `settings.ini` → 默认 `false`。
- `Settings::default().theme` 设为 `Theme::system()`（但 `Theme::light()` / `Theme::dark()` 工厂方法继续存在；单元测试中依赖确定明暗的地方显式用 `Theme::light()` / `Theme::dark()` 或 `XIME_DARK`）。

#### 扩展 `Metrics` 默认几何（对齐 MSIME `FcitxPanelGeometry` / `CandidateChromeMetrics.h`）

```rust
pub struct Metrics {
    pub pad_x: i32,            // 默认 4（原 11）
    pub pad_y: i32,            // 默认 4（原 6）
    pub item_pad_x: i32,       // 默认 8（原 9）
    pub item_gap: i32,         // 默认 2（原 4）
    pub row_gap: i32,          // 默认 1（原 2）
    pub radius: i32,           // 默认 10（原 11）
    pub hl_radius: i32,        // 默认 6（原 7）
    pub hl_pad_y: i32,         // 默认 1
    pub border_w: i32,         // 默认 1
    // 新增：MSIME 风格精细控制
    pub font_size: i32,        // 默认 15（范围 10..=28）
    pub opacity: u8,           // 默认 100（范围 50..=100，仅作用于卡片 bg 与 border）
    pub min_width: i32,        // 默认 0（skin.toml min_width_dip 可覆写，范围 0..=640）
    pub show_header: bool,     // 默认 true（首行拼音 + 页码）
    pub show_preedit: bool,    // 默认 true（首行内显示拼音）
    pub show_page_number: bool,// 默认 true（首行右侧显示 1 / N 与 ‹ ›）
    pub show_selected_bar: bool,// 默认 false（选中项左侧 3px 竖条）
    pub show_shadow: bool,     // 默认 true（柔和圆角外阴影）
    pub number_with_dot: bool, // 默认 false（无点序号 "1 你好"）
}
```

### 3.2 MSIME `skin.toml` 外部皮肤包模块（`xime-core/src/skin.rs`）

采用纯 Rust 手写轻量 TOML 子集解析器（约 250–350 行，零外部 crate，符合 `xime-core` 路线）：

- **支持的 TOML 语法**：
  - `#` 注释（注意跳过双引号/单引号字符串内部的 `#`，例如 `"#2C7A4B"` 绝不能被当成注释截断！）
  - `[section]` 与点分表头 `[candidate.light]`、`[candidate.dark]`、`[candidate_window]`、`[supports]`
  - 键值类型：双引号/单引号字符串、布尔（`true`/`false`）、整数/浮点（如 `min_width_dip = 176`、`opacity = 0.9`）、字符串数组（`layouts = ["horizontal", "vertical"]`）
  - 未知段与未知键（如 `[candidate_window.decoration]`、`[toolbar]`、`[animation]`、`[license]`）静默跳过，保证兼容完整 MSIME 社区皮肤包。
- **CSS 颜色解析 `parse_css_color(s: &str) -> Option<u32>`**：
  - `transparent` → `argb(0, 0, 0, 0)`
  - `#RGB`、`#RGBA`（alpha 在最后）、`#RRGGBB`、`#RRGGBBAA`（alpha 在最后）
  - `rgb(r, g, b)`、`rgba(r, g, b, a)`（`r/g/b` 0..=255，`a` 0.0..=1.0 浮点）
  - 全部通过 `crate::render::argb(a, r, g, b)` 转成预乘 ARGB8888。
- **主题叠加与对比度推导**：
  - `base` 解析：`system` | `shuishan` | `light` | `paper` | `night` | `ink`（Windows 专属 `fluent`/`wechat` 等兜底为 `system`）。
  - 明暗模式确定：若 `base` 自身为固定明暗（如 `shuishan`/`night`/`ink` 固定暗，`light`/`paper` 固定亮），优先按 `base` 明暗（除非 `[supports].themes` 仅声明另一种）；`base = "system"` 时跟随 `detect_system_dark()` 并检查 `[supports].themes`。
  - 槽位叠加：`base` → `[candidate.<mode>]`；若包只设了 `accent` 未设 `selected`：基于内置主题时派生 `alpha = 0x24`（14%）浅底，基于 `system` 时用实心 `accent`；若最终 `sel_bg` 的 alpha ≥ 217（0.85）且未显式指定 `selected_text`，按 WCAG 2 相对亮度自动在 `#FFFFFF` 与 `#1A1A1A` 中选对比度更高者，同时 `sel_number` 派生为同色 82% alpha（`0xD1`）。
- **目录搜索与安全校验**：
  - `is_valid_skin_id(id: &str) -> bool`：非空、不含 `/` `\` `..` `\0`、首字符不为 `.`。
  - 皮肤目录：`skin_dirs()` 按顺序返回 `$XDG_CONFIG_HOME/xime/skins`（或 `~/.config/xime/skins`）→ `$XDG_DATA_HOME/xime/skins`（或 `~/.local/share/xime/skins`）→ `/usr/share/xime/skins`。
  - `config::resolve_theme(spec)` 解析顺序：
    1. 内置主题名（`system` / `shuishan` / `light` / `paper` / `night` / `ink` / `dark`）
    2. `skin:<id>` → `skin::load_skin_by_id(id)`
    3. `fcitx:<name>` → `find_fcitx(name)`
    4. 文件路径（`*/skin.toml` → `skin::load_skin_file`；`*.ini`/`*.conf` → 原有逻辑）
    5. 短名查找：`$XDG_CONFIG_HOME/xime/themes/<spec>.{ini,conf}` → `skin::load_skin_by_id(spec)` → `find_fcitx(spec)`

### 3.3 渲染数据流与候选窗本体（`CandidateFrame` + `candidate.slint` + 外阴影）

#### 统一数据流

```text
Wayland (wayland.rs) ──────────────┐
                                   ├──► CandidateFrame { preedit, cands, selected, page_index, page_count, has_prev, has_next, mode }
DBus (fcitx_dbus.rs)               │          │
  Snapshot (+ page, page_count) ───┤          ▼
  → PopupSink::show_frame()        │    SharedSlint::render_frame(&frame, scale, &style)
  → layer_popup / x11_popup ───────┘          │
CLI (--ui-probe) ──────────────────┘          ▼
                                    SlintUi (candidate.slint)
                                      → 预乘 RGBA8 裁切卡片 (card_w, card_h)
                                      → apply_card_shadow (解析圆角 SDF 高斯外阴影)
                                      → (phys_w, phys_h, Vec<u32>, ShadowInsets)
```

#### `ui/candidate.slint` 布局规范

- **候选卡片外框**：
  - `border-radius: Theme.radius`（默认 `10px`）
  - `background: Theme.bg`（Rust 侧已叠加 `metrics.opacity` 到 `bg` 与 `border`，不淡化文字）
  - `border-width: Theme.border-w`（默认 `1px`）、`border-color: Theme.border`
  - `min-width: Theme.min-width`
  - 内层 `VerticalLayout { padding-left: Theme.pad-x; padding-right: Theme.pad-x; padding-top: Theme.pad-y; padding-bottom: Theme.pad-y; spacing: 2px; }`
- **首行 Header**（条件：`Theme.show-header && (show-preedit-row || show-pager-row)`）：
  - `height: max(26px, Theme.font-size + 10px)`，`padding-left: 6px; padding-right: 4px; spacing: 6px;`
  - 左侧（`if show-preedit-row`）：`HorizontalLayout { spacing: 1.5px; Text { text: preedit; color: Theme.preedit-color; font-size: Theme.font-size; font-weight: 600; } Rectangle { width: 1.5px; height: Theme.font-size; y: ...; border-radius: 0.75px; background: Theme.caret-color; } }`
  - 中间弹性占位：`Rectangle { horizontal-stretch: 1; background: transparent; }`
  - 右侧（`if show-pager-row`，即 `Theme.show-page-number && page-count > 1`）：
    - 页码 `Text { text: "\{page-index + 1} / \{page-count}"; color: Theme.number; font-size: max(11px, Theme.font-size - 2px); }`
    - 上一页 `‹`（宽度 `18px`，颜色 `has-prev ? Theme.number : Theme.arrow-disabled`）
    - 下一页 `›`（宽度 `18px`，颜色 `has-next ? Theme.number : Theme.arrow-disabled`）
  - 当首行关闭（`!Theme.show-header`）但仍有翻页时，退回在候选列表两端显示 `‹` / `›`（保持精简模式可用）。
- **候选项 `Chip`**：
  - `height: Theme.row-height`（默认 `Theme.font-size + 12px`，即 15px 字号下 27px 高，上下各 ~6px 留白）
  - `border-radius: Theme.hl-radius`（默认 `6px`）
  - `background: selected ? Theme.sel-bg : transparent`
  - 选中竖条（`if selected && Theme.show-selected-bar`）：`x: 2px; y: (parent.height - self.height) / 2; width: 3px; height: max(10px, Theme.font-size * 0.8); border-radius: 1.5px; background: Theme.sel-bar-color;`
  - 内层 `HorizontalLayout`：`padding-left: Theme.show-selected-bar ? Theme.item-pad-x + 6px : Theme.item-pad-x`，`padding-right: Theme.item-pad-x`，`spacing: 4px`
  - 序号 `Text`：`text: Theme.with-dot ? "\{index}." : "\{index}"`，`font-size: max(10px, Theme.font-size * 0.8)`，`color: selected ? Theme.sel-number : Theme.number`
  - 正文 `for seg in segments : SegView`：`color: selected ? Theme.sel-text : Theme.text`
- **OSD（ModeBadge 卡片风）**：
  - `height: 32px`，`min-width: 36px`，`border-radius: 8px`，`background: Theme.bg`，`border-width: max(1px, Theme.border-w)`，`border-color: Theme.border`
  - `padding-left: 10px; padding-right: 10px;`
  - `Text { text: osd-label; color: Theme.text; font-size: 16px; font-weight: 500; horizontal-alignment: center; vertical-alignment: center; }`

#### 柔和圆角外阴影（`ui_slint.rs` 纯 Rust 像素后处理）

借鉴 MSIME `NativeCanvasChrome.h:433-472`：
- 候选窗默认阴影参数（逻辑像素）：`left = 10, right = 10, top = 6, bottom = 14`，`offset_y = 4.0`，`sigma = 4.5`，`alpha = 0.20`。
- OSD 默认阴影参数（逻辑像素）：`left = 8, right = 8, top = 6, bottom = 10`，`offset_y = 2.0`，`sigma = 3.0`，`alpha = 0.16`。
- 数学实现：
  - 圆角矩形有符号距离 `sdf_round_rect(px, py, rect, r)`；
  - 用 7 阶 Abramowitz & Stegun `erfc_approx(x)`（精度 `< 1.5e-7`，零额外依赖）算高斯衰减 `a = shadow_alpha * 0.5 * erfc(dist / (sigma * sqrt(2)))`；
  - 卡片内部像素直接用 Slint 源像素跳过阴影计算；边缘与外侧将预乘卡片像素 `source-over` 合成到预乘黑阴影上；
  - 返回 `(out_w, out_h, out_pixels, ShadowInsets)`，并在 `layer_popup.rs` 和 `x11_popup.rs` 摆放窗口时把坐标向左上补偿 `(insets.left, insets.top)`，保证卡片本身紧贴光标！
  - 支持 `style.theme.metrics.show_shadow == false` 或环境变量 `XIME_SHADOW=0` 时零开销跳过阴影，返回 `ShadowInsets::ZERO`。

---

## 四、编排与分阶段任务清单（CodeBuddy 执行蓝图）

本计划拆为 **4 个串行 Phase（T1 → T2 → T3 → T4）**，在当前 worktree（`skyitachi/replicate-msime-ui`）上按依赖顺序执行，每个 Phase 完成即可独立编译、测试并做一次清晰提交：

```text
T1 (xime-core: 完整色槽 + 6 套 MSIME 内置主题 + 系统明暗探测 + Metrics 扩展)
  │
  ▼
T2 (xime-core: MSIME skin.toml 纯 Rust 解析器 + CSS 颜色 + 皮肤目录扫描与接入)
  │
  ▼
T3 (全前端 CandidateFrame + candidate.slint 卡片/首行/OSD 重构 + ui_slint 解析圆角外阴影与定位补偿)
  │
  ▼
T4 (CLI 探针/主题列表 + 设置页 schema/model/Segmented 适配 + 离屏视觉验收 + 全量回归测试)
```

### Task T1：完整色槽、6 套 MSIME 内置主题与 `Metrics` 扩展

- **目标文件**：
  - `xime-rs/crates/xime-core/src/popup.rs`
  - `xime-rs/crates/xime-core/src/config.rs`
  - （同步检查受 `Colors` / `Metrics` 字段变更影响的 `xime-rs/src/ui_slint.rs`、`xime-rs/src/cli.rs`、`xime-rs/src/settings/model.rs`，确保本阶段即可通过全 workspace 编译与测试）
- **核心改动**：
  1. 扩展 `popup::Colors` 到 11 个色槽（见 §3.1），新增 `Colors::from_basic(...)` 或直接构造器，更新 `popup::paint`（Canvas 回退）使用 `sel_bg` / `sel_text` / `number`，保留英文态换强调色语义。
  2. 调整 `popup::PAD_X=4, PAD_Y=4, ITEM_PAD_X=8, ITEM_GAP=2, ROW_GAP=1, RADIUS=10` 及 `Metrics::default()`（含新增的 `font_size`, `opacity`, `min_width`, `show_header`, `show_preedit`, `show_page_number`, `show_selected_bar`, `show_shadow`, `number_with_dot`）。
  3. 在 `config.rs` 新增 `detect_system_dark()`（支持 `XIME_DARK` 覆盖、gsettings、kdeglobals、gtk settings.ini）与 6 套内置主题工厂：`Theme::system()`、`Theme::shuishan()`、`Theme::light()`、`Theme::paper()`、`Theme::night()`、`Theme::ink()`，保留 `Theme::dark()` 别名。
  4. `config::resolve_theme` 识别全部内置主题名；`config::Settings::apply` 支持 `[xime]` 下新增布尔/数值键及 `[colors]` / `[metrics]` 新增键；向后兼容只写 `accent` 的旧 `[colors]` 配置。
  5. 新增 `config.rs` 单测覆盖：6 套内置主题解析、WCAG 对比度检查、`detect_system_dark` 在 `XIME_DARK` 与解析辅助函数上的行为、新配置键热重载与旧配置兼容性。
- **完成标准**：
  - `cd xime-rs && cargo test --workspace` 全部通过（0 failure，0 warning）；
  - 提交 commit：`feat(theme): add MSIME built-in palettes, full color slots, and system dark detection`。

### Task T2：MSIME 风格 `skin.toml` 纯 Rust 解析器与皮肤包加载

- **目标文件**：
  - 新增 `xime-rs/crates/xime-core/src/skin.rs`
  - `xime-rs/crates/xime-core/src/lib.rs`（导出 `pub mod skin;`）
  - `xime-rs/crates/xime-core/src/config.rs`（`resolve_theme` 接入 `skin:<id>` / `skin.toml` 路径 / `skins/` 目录查找；`watched_paths` 可选保持聚焦 `config.ini`）
- **核心改动**：
  1. 实现零依赖 `skin.toml` 解析器：正确处理引号内 `#`、`[supports]`、`[candidate_window]`、`[candidate.light]`、`[candidate.dark]`、数组与布尔/浮点值、静默忽略未知扩展段（装饰图/工具栏/动效/license）。
  2. 实现 `parse_css_color`（`#RGB`、`#RGBA`、`#RRGGBB`、`#RRGGBBAA`、`rgb()`、`rgba()`、`transparent`）与 WCAG 对比度推导 `readable_selected_text`。
  3. 实现 `SkinManifest::to_theme(dark: bool) -> Theme`（按 §3.2 叠加 `base` + 明暗配色 + 几何限制夹紧）。
  4. 实现 `is_valid_skin_id`、`skin_dirs`、`find_skin`、`list_skins`、`load_skin_by_id`、`load_skin_file`。
  5. 编写完备单元测试（合法静态皮肤、alpha-last hex & rgba、仅设 `accent` 派生选中态、不透明浅色选中底自动推导黑字、未知段忽略、路径穿越 id 拒绝、目录优先级覆盖）。
- **完成标准**：
  - `cd xime-rs && cargo test --workspace` 全部通过（0 warning），`xime-core/Cargo.toml` 无新增依赖；
  - 提交 commit：`feat(skin): add zero-dependency MSIME skin.toml parser and loader`。

### Task T3：候选窗本体复刻（首行拼音/页码 + 无点弱化序号 + 选中竖条 + 外阴影 + 卡片风 OSD）

- **目标文件**：
  - `xime-rs/crates/xime-core/src/popup.rs`（定义 `CandidateFrame`、`ShadowInsets`）
  - `xime-rs/crates/xime-core/src/session.rs`（`Snapshot` 增 `page`/`page_count`；`PopupSink` 增 `show_frame`）
  - `xime-rs/ui/candidate.slint`（完整 MSIME 候选窗 + 首行 + OSD）
  - `xime-rs/src/ui_slint.rs`（`write_style` 映射全部新色槽与开关、`render_frame`、`apply_card_shadow`、`ShadowInsets`、更新 `SharedSlint` 与 `MockBackend` 单测）
  - `xime-rs/src/wayland.rs`（`popup_update` 构造 `CandidateFrame` 并传入 `SharedSlint`；保留客户端内联 `send_preedit`）
  - `xime-rs/src/fcitx_dbus.rs`、`xime-rs/src/layer_popup.rs`、`xime-rs/src/x11_popup.rs`（透传 `CandidateFrame`，坐标摆放补偿 `ShadowInsets`）
- **核心改动**：
  1. 打通 `CandidateFrame` 全链路：Wayland、`layer_popup`、`x11_popup` 均携带真实 `preedit`、`selected`、`page_index`、`page_count`、`has_prev`、`has_next`。
  2. 重写 `ui/candidate.slint`：统一卡片外框 + 可开关首行（强调色半粗体 `preedit` + `1.5px` 光标 + 右侧 `1 / N ‹ ›`）+ 无点 0.8× 弱化序号 + 可选 3px 左侧竖条 + 卡片风 OSD（高 32px / 圆角 8px / 主题底色与描边）。
  3. 在 `ui_slint.rs` 实现纯 Rust 解析圆角 SDF 外阴影 `apply_card_shadow`（含快速内部跳过、`erfc` 近似、预乘 `source-over` 合成、`XIME_SHADOW=0` / `show_shadow=false` 短路）。
  4. 调整 `estimate` / `grid_cell_w` 考虑 `font_size`、首行高度、可选竖条 `6px` 留白与 `min_width`。
  5. 为阴影算法、opacity 淡化、`ShadowInsets` 偏移补偿、新 `MockBackend` 渲染 RPC 补齐纯 Rust 单测（**严禁在主包单测调用真实 `SlintUi::new()`**）。
- **完成标准**：
  - `cd xime-rs && cargo test --workspace` 全通过（0 warning）；
  - `cargo check --features embed-data` 通过；
  - 提交 commit：`feat(ui): replicate MSIME candidate card, preedit/pager header, shadow, and mode badge`。

### Task T4：CLI 探针、设置项接入、离屏视觉验收与文档收尾

- **目标文件**：
  - `xime-rs/src/cli.rs`（更新 `--theme` 帮助、`--list-themes` 列内置/skin/fcitx5、`--dump-theme` 打印完整色槽与开关、`--ui-probe` 使用 `CandidateFrame`）
  - `xime-rs/src/settings/schema.rs`、`xime-rs/src/settings/model.rs`、`xime-rs/src/settings/form.rs`、`xime-rs/src/settings/view_slint.rs`、`xime-rs/ui/settings.slint`
  - `xime-rs/packaging/config.ini.example`（补充新主题与外观开关示例注释）
- **核心改动**：
  1. CLI 更新：`--list-themes` 分组输出「内置主题（6 套）」「MSIME 皮肤包（skin.toml）」「fcitx5 主题」；`--dump-theme` 输出全部色槽与显示开关；`--ui-probe` 传入真实 `preedit` / `page_index` / `page_count` / `has_prev` / `has_next`。
  2. 设置页接入：
     - `THEME` 预设扩充为 6 套内置主题（跟随系统 / 水杉 / 浅色 / 纸白 / 夜青 / 墨），同步修复 `ui/settings.slint` `Segmented` 在 6 项时的宽度防溢出；保留已存的 `skin:*` / `fcitx:*` 外部主题不丢值；
     - 新增外观开关与步进项：`show_header`（首行拼音与页码）、`show_selected_bar`（选中竖条）、`show_shadow`（柔和阴影）、`font_size`（字号 `10..=28`），在 `model.rs` 实现增量 patch 写回 `config.ini` 并补单测。
  3. 离屏视觉验收：编译 release 后运行 `--ui-probe` / `--osd-probe` 生成至少以下验收图（写到 `/tmp/xime-msime-verify/`）并用尺寸/非空检查确认：
     - 6 套主题横排（`system`/`shuishan`/`light`/`paper`/`night`/`ink`）
     - `shuishan` 竖排、网格、开启 `show_selected_bar`、隐藏首行
     - 临时 `skin.toml` 皮肤包加载渲染（含自定义颜色、圆角、`show_selected_bar = true`）
     - HiDPI `scale=2.0` 渲染
     - OSD `中` / `英` 卡片风徽章
  4. 跑完整回归：`cd xime-rs && cargo test --workspace --release && cargo check --features embed-data --tests`。
- **完成标准**：
  - 全量测试 0 failure、0 warning；离屏探针全部成功产出合理尺寸图像；
  - 提交 commit：`feat(ui): wire MSIME themes, skin.toml, and appearance options into CLI and settings`。

---

## 五、总验收清单（AGY 终审口径）

1. `cargo test --workspace` 全绿，新增测试覆盖主题色槽、系统明暗探测、`skin.toml` 解析与越界防护、阴影与定位补偿、`settings/model.rs` 增量写回。
2. `xime-core/Cargo.toml` 依赖树保持零新增（仅 `libc` + `tiny-skia`）。
3. `wayland-ime/` 零变更（`git diff --name-only` 校验）。
4. 离屏探针实测截图肉眼验收：圆角卡片、1px 边框、外阴影柔和无断层、首行拼音与 `1 / N ‹ ›` 排版对齐、无点弱化序号、选中竖条与卡片风 OSD 符合 MSIME 设计规范。
