# xime 设置页「程序选择器」功能与可执行任务计划

> **状态**：已完成（2026-12-13，`xime` v0.7.0）
> **前置基线**：P2 已完成并发布 `xime` v0.6.0（commit `3e9cebb`，tag `p2-complete`；全前端配置热重载、侧信道收口、KDE 切换清理）
> **目标读者**：执行者（Claude Code）
> **日期**：2026-12-13
> **规模总览**：4 个 Phase，共 **9 个原子任务**（每个任务一次可编译提交）
>
> **执行结果**：9 项全部完成。`cargo test --workspace --release` 209 项通过 / 0 warning。
> 真机键盘通道验证：设置页按 `Ctrl+2` 进入「按应用」页 → 输入 `kon` 实时过滤出
> Konsole/KRunner/KPatience → `↑`/`↓` 移动、`Esc` 只收起列表不关窗 → `Enter`
> 选中写入 `konsole = en` → `Ctrl+S` 保存 → 运行中的 `xime --both` 无需重启，
> 全局中文下 Konsole 仍按 `[apps]` 直通英文。指针点击路径因本机注入不可靠，
> 由离屏 `PickerState` 单测覆盖核心命令逻辑。

---

## 一、目标与范围

### 1.1 目标

当前 `xime --settings` 的「按应用分默认输入法」页（[`xime-rs/ui/settings.slint:414-474`](../../xime-rs/ui/settings.slint)）只能靠用户自己猜并手输 `WM_CLASS` / `program` 名称（例如 `konsole`、`code*`）。本计划新增**内联式程序选择器**，达成：

1. 自动拉取本机已安装的桌面应用列表，并融合「当前焦点应用」与「已记住的应用」；
2. 支持中/英文显示名与匹配键的实时模糊/子串搜索；
3. 支持鼠标点击与纯键盘（`↑`/`↓`/`Enter`/`Esc`）选中，直接填入现有 `[apps]` 规则表（已存在同键规则时原地更新，不产生重复行）；
4. 完整保留手动输入兜底（用户仍可直接输入未安装 `.desktop` 的程序名或 `code*` 尾通配符）；
5. 保存后沿用 P2 的 `notify_reload_config()` 机制，**无需重启输入法立即在 Wayland 与 DBus 双端生效**。

### 1.2 明确不做（Non-Goals）

| 不做项 | 原因 |
|---|---|
| 枚举运行期 `/proc` 进程列表 | 后台守护进程/Electron 子进程噪声大、二进制名常与 `WM_CLASS` 不一致，且在容器/沙箱 PID namespace 下不可靠 |
| 列表内渲染应用图标 | 项目刻意关闭 Slint 图片解码 feature 且无 PNG/SVG 解码器，零依赖与软件渲染性能优先 |
| 编辑 `.desktop` 文件或从设置页启动应用 | 超出输入法配置职责 |
| 改动 `[apps]` 的 `config.ini` 格式、`Value::Table` 契约或 CLI `--set apps=...` | 保持向下兼容与 `PrintView` / 未来 GTK/Qt 视图无感 |
| 引入新 Rust crate（如 `freedesktop-desktop-entry`、`fuzzy-matcher`） | `.desktop` 子集解析 + 排序不到 250 行纯 `std`，守住静态体积与构建时间 |
| 修改已冻结的 C 版 `wayland-ime/` | 项目长期约束 |

---

## 二、程序列表来源、`.desktop` 解析与性能约束

### 2.1 扫描来源与目录优先级

高优先级目录在前，同匹配键去重时保留最先命中的高优先级元数据：

1. **当前焦点应用（最高展示优先级）**：
   - 调用 `app_name::remote_pushed().ok().flatten().or_else(app_name::current)`（**严禁使用 `app_name::last()`**，`xime --settings` 是独立进程，本进程 `Cache.last` 恒为空）；
   - 过滤掉空串与 `"xime-settings"`（设置页自身 `APP_ID`，[`settings/window.rs:46`](../../xime-rs/src/settings/window.rs)）。
2. **已记住的应用（次高展示优先级）**：
   - 调用 `xime_core::app_mode::entries()` 读取 `$XDG_STATE_HOME/xime/app-modes.tsv`，附带当前记住的状态提示（如「已记住：英文」）。
3. **`.desktop` 应用目录（按以下顺序去重扫描）**：
   - `$XDG_DATA_HOME/applications`（未设则 `$HOME/.local/share/applications`）
   - `$XDG_DATA_DIRS` 按 `:` 拆分后的每个 `<dir>/applications`（未设时回退 `/usr/local/share/applications`、`/usr/share/applications`）
   - 显式追加（防止某些精简会话未写入 `XDG_DATA_DIRS`）：
     - `$HOME/.local/share/flatpak/exports/share/applications`
     - `/var/lib/flatpak/exports/share/applications`
     - `/var/lib/snapd/desktop/applications`
   - 目录深度限制：**仅扫顶层 + 最多 1 层子目录**，不跟随指向目录的符号链接（防循环）；只读文件名以 `.desktop` 结尾且去掉后缀后主干非空的文件（本机实测 `~/.local/share/applications/` 确实存在主干为空的 `.desktop` 异常文件，必须跳过）。

### 2.2 `.desktop` 解析规则（纯 `std`，零新依赖）

> **关键实现注意**：不要直接复用 `config::Ini::parse` 解析 `.desktop`——`Ini` 会把同文件后段覆盖到全局结构，而真实 `.desktop` 文件（如本机 `dev.zed.Zed.desktop`）包含 `[Desktop Action NewWorkspace]` 段，里面也有 `Name=` 与 `Exec=`，混读会把主应用的 `Name` 覆盖成 `"Open a new workspace"`！

因此手写专用单遍扫描函数 `parse_desktop_str(desktop_id: &str, content: &str, prefer_zh: bool) -> Option<AppEntry>`：

1. **严格段限定**：仅解析 `[Desktop Entry]` 段内的 `Key=Value`；遇到任何其他 `[...]` 段头（如 `[Desktop Action ...]`）立即 `break`。
2. **准入过滤**：
   - `Type` 必须精确等于 `Application`（跳过 `Link`、`Directory` 或缺失）；
   - `Hidden=true` 一律跳过；
   - `NoDisplay=true` 默认跳过（过滤掉 `url-handler`、`kcm_*`、`xime.desktop`、辅助协议处理器等；但若该应用已出现在焦点或 `app-modes.tsv` 中，仍会从前两个来源出现）；
   - 跳过 `key == "xime-settings"` 或 `key == "xime"`（避免用户误把输入法自己加进规则，**执行时确认**：是否允许对 `xime-settings` 配规则——`window.rs:44-45` 注释曾提过可对设置页生效，但普通用户几乎不需要，建议仅过滤焦点来源里的 `xime-settings` 避免一打开设置页就自举置顶）。
3. **显示名本地化**：
   - 按 `LC_ALL` / `LC_MESSAGES` / `LANG` 是否含 `zh` 判定 `prefer_zh`；
   - `prefer_zh == true` 时显示名优先级：`Name[zh_CN]` > `Name[zh_Hans]` > `Name[zh]` > `Name` > `key`；
   - `prefer_zh == false` 时优先级：`Name` > `key`；
   - 同时把 `Name`（英文原名）、`Name[zh_CN]`、`GenericName`、`GenericName[zh_CN]`、`Keywords`、`Keywords[zh_CN]`、`key`、`desktop_id` 全部转小写拼入 `search_blob`，让中文用户搜 `"konsole"`、`"terminal"` 或 `"终端"` 均能命中 Konsole。

### 2.3 去重、排序、懒加载与渲染上限

1. **跨源合并去重**：
   - 以归一化后的 `key` 为唯一键存入 `HashMap<String, AppEntry>`；
   - 当焦点/记忆源与 `.desktop` 源命中同一 `key` 时，**合并为一条**：保留较高的 `AppSource` 权重（`CurrentFocus > Remembered > Desktop`），同时继承 `.desktop` 的友好 `display_name` 与完整 `search_blob`（使已记住的 `konsole` 同样能用「终端」搜到）。
2. **排序策略**：
   - **空查询词**：按 `source`（`CurrentFocus` → `Remembered` → `Desktop`）升序，同源按 `display_name` / `key` 小写字典序；
   - **非空查询词**（trim + 小写；若含多个空格分词则要求全部词均命中 `search_blob`）：
     - 分档打分（越小越靠前）：
       - `0`：`key == query`（精确命中匹配键）
       - `1`：`key.starts_with(query)`
       - `2`：`display_name_lc.starts_with(query)`
       - `3`：`key.contains(query)`
       - `4`：`display_name_lc.contains(query)`
       - `5`：`search_blob.contains(query)`（命中英文名/关键词/desktop ID）
     - 同档内按 `source` 优先级 → `key.len()` 升序 → `key` 字典序。
3. **懒加载**：
   - `AppCatalog` **不在 `xime --settings` 启动时扫描**（避免打开默认的「外观」页时白白扫盘）；
   - 仅在用户首次聚焦/编辑搜索框或点击展开按钮（`PickerToggle` / `PickerQuery`）时执行一次 `AppCatalog::load()` 并缓存在 `PickerState` 中；后续所有过滤均为纯内存扫描（几百条 < 0.5ms）。
4. **渲染上限**：
   - 下发给 Slint 的 `picker-items` 固定上限 **`MAX_PICKER_RESULTS = 20`**（软件渲染 20 行极快，且 200px 视口内一屏约显示 6 行）；
   - 当匹配总数超过 `20` 时置 `picker-truncated = true`，列表底部显示一行弱化提示「已显示前 20 项，继续输入关键字缩小范围」。

---

## 三、匹配键（`key`）选择与常见坑（核心难点）

`[apps]` 规则在运行期经 [`xime_core::config::match_app`](../../xime-rs/crates/xime-core/src/config.rs) 与 [`xime_core::app_mode::normalize`](../../xime-rs/crates/xime-core/src/app_mode.rs) 匹配的是 **归一化后的 `WM_CLASS` / Wayland `app_id` / fcitx `program`**，而不是给用户看的显示名（如「终端」「微信」）。

### 3.1 推导优先级

```text
1. StartupWMClass（首选，直接对应 WM_CLASS / app_id）
      ↓ 缺失或非法
2. Exec 提取的真实可执行程序名（剥离包装器、参数、字段代码与脚本后缀）
      ↓ 为空或不可靠（如 sh -c / xdg-open）
3. .desktop 文件名 ID（去 .desktop 后缀，剥离末尾哈希段后归一化）
```

最终产出的 `key` **必须经过 `app_mode::normalize()`**，且满足 `settings/model.rs:298-303` 校验规则（非空、不含空白字符）。显示名仅用于 UI 展示和搜索；列表中每行同时展示 `display_name` 与浅色 `key`，让用户清楚知道写入 `config.ini` 的真正匹配键。

### 3.2 常见坑与逐条对策（结合本机 `.desktop` 实测）

| # | 真实场景 / 坑点 | 实测案例（本机目录） | 正确处理 |
|---|---|---|---|
| 1 | **`Exec=env KEY=VAL ...` 包装器** | `orca.desktop` / `cherry_studio.desktop`：`Exec=env DESKTOPINTEGRATION=1 /home/.../orca.appimage --no-sandbox %U` | 词法拆解后识别 `env`，跳过 `-i` / `-u NAME` / `--unset=...` / 含 `=` 的环境变量赋参，取其后的真实可执行词 |
| 2 | **`Exec=pkexec` / `sudo` / `gamemoderun` 等前缀** | `org.kde.ksystemlog.desktop`：`Exec=pkexec env DISPLAY=$DISPLAY ... ksystemlog` | 循环剥离白名单前缀（`env`、`pkexec`、`sudo`、`gamemoderun`、`prime-run`、`mangohud`、`firejail`、`bwrap`、`dbus-launch`），直到遇到真实命令 |
| 3 | **`app_mode::normalize` 对 `.appimage` / `.sh` 的截断大坑** | `app_mode::normalize("cherry_studio.appimage")` 会因 `rsplit_once('.')` 返回 **`"appimage"`**！`pycharm.sh` 会返回 **`"sh"`**！ | `extract_exec_key` 拿到 basename 后，**先剥离**常见可执行后缀（`.appimage`、`.sh`、`.py`、`.bin`、`.exe`，大小写不敏感），再调用 `app_mode::normalize` |
| 4 | **`Exec` 引号、转义与 `%U`/`%f` 字段代码** | `Exec="/opt/My App/my-app" --open %U` | 按 XDG Desktop Entry Exec 规范处理双引号/单引号与 `\` 转义，跳过所有以 `%` 开头的字段代码 |
| 5 | **Flatpak / Snap 导出条目** | `Exec=/usr/bin/flatpak run --branch=stable com.spotify.Client %U`、`Exec=env BAMF_DESKTOP_FILE_HINT=... /snap/bin/firefox %u` | 识别 `flatpak run`：跳过所有 `--*` / `-*` 选项，取第一个非选项参数作为 `<APP_ID>` 再 `normalize`；识别 `snap run` 同理；若该条目有 `StartupWMClass` 则优先直接用 `StartupWMClass` |
| 6 | **`sh -c` / `bash -c` / `xdg-open` 不可靠命令** | `Exec=xdg-open https://kubuntu.org`、`Exec=sh -c "..."` | 命中这类 shell/opener 命令时 `extract_exec_key` 返回 `None`，自动回退到优先级 3（desktop 文件 ID） |
| 7 | **Telegram / Electron 生成的随机哈希 `.desktop` ID** | 本机 `~/.local/share/applications/org.telegram.desktop._87a060d977c35c495d2bd98c2d47db86.desktop` | 优先取 `StartupWMClass` / `Exec`；回退到 desktop ID 时，若末段形如 `_[0-9a-f]{16,}` 则先截掉该段再调 `app_mode::normalize` |
| 8 | **`[Desktop Action ...]` 覆盖主条目** | `dev.zed.Zed.desktop` 底部有 `[Desktop Action NewWorkspace]` | 扫描器在离开 `[Desktop Entry]` 段后立即 `break` |
| 9 | **`NoDisplay=true` 与 `url-handler` 噪声** | `com.t3tools.T3Code.desktop`、`clash-verge-handler.desktop`、`xime.desktop` | 默认跳过 `NoDisplay=true` 与 `Hidden=true`；仅保留焦点/记忆源中真实活跃过的应用 |
| 10 | **同名应用 / `Exec` 与真实 `app_id` 偏差** | `dev.zed.Zed.desktop` 无 `StartupWMClass`，`Exec` 为 `zed-editor`，但 Wayland `app_id` 为 `dev.zed.Zed`（归一为 `zed`） | 列表副标题明示即将写入的 `key`；输入框保留完全可编辑的手动录入兜底（用户也可点「诊断」页或 `xime --app-name` 核对实际收到的应用名） |
| 11 | **空主干异常 `.desktop` 文件** | 本机 `~/.local/share/applications/.desktop` | `file_stem` 为空或以 `.` 开头且无主干时直接跳过 |

---

## 四、Slint UI 与键盘交互设计

### 4.1 选型：内联展开选择器（严禁 `PopupWindow` 与 `std-widgets`）

- **不用 `PopupWindow`**：`MinimalSoftwareWindow` 下弹层定位/裁切不确定，[`ui/settings.slint:8-9`](../../xime-rs/ui/settings.slint) 已明确规避弹层；
- **不用 `std-widgets`**：[`ui/settings.slint:585-587`](../../xime-rs/ui/settings.slint) 明确禁止 `ScrollView` / `ComboBox` / `LineEdit`，仅用内置 `Flickable`、`TextInput`、`FocusScope`、`Rectangle`、`TouchArea`。
- **防焦点丢失的顶层状态解耦（关键架构约束）**：
  - 当前 [`view_slint.rs:197-205`](../../xime-rs/src/settings/view_slint.rs) 的 `push_model()` 每次都会重建整个 `groups` Model，从而重建 `FieldRow` 并清空其局部属性与输入框焦点！
  - 因此选择器状态**绝不放进 `FieldData` 或 `FieldRow` 局部变量**，而是挂在顶层 `SettingsWindow` 属性上：
    - `in-out property <bool> picker-open: false;`
    - `in-out property <string> picker-query: "";`
    - `in-out property <string> picker-mode: "en";`
    - `in property <[AppCandidate]> picker-items;`
    - `in-out property <int> picker-selected: 0;`
    - `in property <bool> picker-truncated: false;`
  - 搜索、移动高亮、展开/收起只更新 `picker-*` 属性，**不调用 `push_model()`**，`TextInput` 焦点与光标 100% 稳定；仅当确认添加规则时才写 `Controller` 并调 `push_model()`。

### 4.2 Slint 语法与软件渲染硬约束核对（源自 `MEMORY.md`）

1. **组件先定义后使用**：新增 `export struct AppCandidate` 放文件顶部数据契约区；新增 `component PickerItem inherits Rectangle` 定义在 `FieldRow` **之前**；
2. **`all.slint` 同步导出**：[`xime-rs/ui/all.slint`](../../xime-rs/ui/all.slint) 必须同步 `import` 并 `export` `AppCandidate`，否则 `slint::include_modules!()` 编译报错；
3. **`for` 不能直接包条件元素**：`for item[idx] in root.picker-items: PickerItem { ... }` 直接生成单个 `PickerItem` 组件，任何条件显示（如「已配置」角标）封装在 `PickerItem` 内部；
4. **收起不占位**：候选面板外层使用 `if root.picker-open : Rectangle { ... }`（不可用 `visible: root.picker-open` 否则收起仍占 200px 高度！）；
5. **`TextInput` 与占位 `Text` 垂直居中**：两者都必须显式设 `height: parent.height; vertical-alignment: center;`（遵循 `MEMORY.md` L43-46 教训）；
6. **不破坏既有 `mod pointer` 坐标测试**：所有 UI 改动仅出现在 Page 1（`PER_APP`）的 `FieldRow`（`f.kind == 2`）内部；Page 0（外观）、左侧导航栏、底栏按钮几何像素零变化，既有 3 个指针测试 100% 不受影响。

### 4.3 界面布局示意（Page 1「按应用分默认输入法」）

```text
规则  [已有规则表：konsole | en | × ...]

┌───────────────────────────────────────┬───┬──────┬──────┐
│ 🔍 搜索或输入程序名，如 konsole/code*  │ ▾ │ 英文 │ 添加 │
└───────────────────────────────────────┴───┴──────┴──────┘
┌─────────────────────────────────────────────────────────┐  ← if picker-open (max 200px, Flickable)
│ ▸ Konsole                        konsole · 当前焦点      │  ← picker-selected == 0 高亮
│   Visual Studio Code             code · 已记住: 英文     │
│   微信                           wechat                  │
│   Cherry Studio                  cherrystudio · 已配置   │
│   ... (最多 20 条，超出时底部显示「仅展示前 20 项」)       │
└─────────────────────────────────────────────────────────┘
```

### 4.4 键盘焦点与 `Esc` / `Ctrl+S` 无冲突规约

| 按键 | `picker-open == true` | `picker-open == false` |
|---|---|---|
| 字符 / 退格 / `*` | 输入到搜索框，触发 `picker-query-changed`，自动展开并实时过滤 | 输入到搜索框，非空时自动展开过滤；无匹配时仍可按 Enter/点击「添加」手动录入（如 `code*`） |
| `↓`（evdev `108`） | `picker-move(1)` 高亮下移（列表内部自动滚入视野或夹紧） | 展开候选列表（`picker-toggle`） |
| `↑`（evdev `103`） | `picker-move(-1)` 高亮上移 | 无动作 |
| `Enter`（evdev `28`） | 若有有效高亮项 → `picker-confirm()` 直接按 `picker-mode` 写入/更新 `[apps]` 表并清空收起；若列表为空且 `picker-query != ""` → 手动 `table-add` 兜底 | 若 `picker-query != ""` → 手动 `table-add` 兜底 |
| `Esc`（evdev `1`） | **`window.rs` 优先拦截**：仅关闭选择器（`picker-close`），**绝不关闭设置窗、绝不置 `close_armed`** | 原有语义：无改动直接关窗，有未保存改动首次提示、二次确认放弃关闭 |
| `Ctrl+S`（evdev `31`） | 收起选择器并立即保存（与底栏提示一致） | 立即保存 |
| `Ctrl+1/2/3`（新增） | 切到第 0/1/2 页（收起选择器） | 切到第 0/1/2 页（方便纯键盘用户与 `ydotool` 验收） |

> **滚动跟随提示**：软件渲染 `Flickable` 内 `picker-selected` 越出可视区（200px ≈ 6 行）时，在 Slint `picker-selected` 变更或 `picker-move` 回调中同步计算 `viewport-y`（Slint 1.19+ 叫 `viewport-y` 或检查 `Flickable` 属性名，**执行时确认** Slint 1.19 `Flickable` 滚动偏移属性名），确保一直按 `↓` 时高亮行始终可见。

---

## 五、数据流与代码落点

### 5.1 新增与修改模块职责划分

```text
xime-rs/
├── ui/
│   ├── all.slint                 # 新增 import/export AppCandidate
│   └── settings.slint            # 新增 AppCandidate、PickerItem、FocusScope、picker-* 属性与回调
└── src/settings/
    ├── apps.rs        [新建]     # AppSource / AppEntry / AppCatalog / scan_desktop_dirs /
    │                             # parse_desktop_str / extract_exec_key / search（纯 Rust，零 UI）
    ├── mod.rs         [微调]     # 声明 pub(crate) mod apps;（Controller / PrintView 零改动）
    ├── model.rs       [微调]     # parse_app_table 按 pattern 去重（后值覆盖前值，防止重复行）
    ├── view_slint.rs  [扩展]     # PickerState（懒加载 + 过滤 + configured 同步）、Cmd::Picker*、
    │                             # wire_callbacks、exec(TableAdd upsert)、离屏键盘/指针测试
    └── window.rs      [扩展]     # key_to_slint_text（补方向键/编辑键）、Esc 优先关选择器、
                                  # XIME_SETTINGS_PAGE + Ctrl+1/2/3、main_loop 持有 PickerState
```

### 5.2 数据流细节（严守「回调不重入」与「不破坏 `Value::Table`」）

1. **Slint → Rust 命令队列**：沿用 [`view_slint.rs:341`](../../xime-rs/src/settings/view_slint.rs) 的 `Rc<RefCell<Vec<Cmd>>>` 队列，新增 6 个命令：
   ```rust
   PickerToggle,
   PickerQuery(String),
   PickerMove(i32),
   PickerSelect(i32),
   PickerConfirm,
   PickerClose,
   ```
2. **两级命令分发（保持 `TextInput` 焦点不丢）**：
   - `PickerToggle` / `PickerQuery` / `PickerMove` / `PickerClose`：由 `PickerState::handle_picker_cmd(...)` 处理，只更新 `ui.set_picker_open` / `ui.set_picker_items` / `ui.set_picker_selected` / `ui.set_picker_truncated`，**不调用 `push_model()`**；
   - `PickerSelect(idx)` / `PickerConfirm`：取出对应 `AppEntry.key`，清空 `picker-query` 并收起 `picker-open = false`，转换为与 `Cmd::TableAdd(id::APPS, key, mode)` 相同的提交流程（upsert 写入 `Controller`）→ 调 `push_model()` → 刷新 `PickerState` 的 `configured` 标记。
3. **向后兼容**：
   - `settings/view.rs` 的 `Controller` trait 与 `PrintView` **一行不改**；
   - `model.rs` 的 `Value::Table`、`encode_rows` / `decode_rows`、`xime --settings --set apps=konsole:en,code*:en` 契约 100% 不变；
   - `TableAdd` 改为 upsert：若当前 `rows` 中已存在同 `pattern`（忽略大小写），覆盖其 `mode` 而不是追加重复行；同时 `parse_app_table` 自身也做按 `pattern` 去重兜底。

---

## 六、分阶段原子任务清单（4 Phase / 9 项原子任务）

> **粒度承诺**：每个原子任务完成后均可独立编译且 `cargo test --workspace` 全绿，对应一次干净提交。

---

### Phase 1：程序目录扫描与 `.desktop` 解析器（零 UI 变更）

#### 前置条件
- 完成「十、执行前检查清单」，确认 `p2-complete`（`3e9cebb`）基线全绿。

#### T1.1：新建 `settings/apps.rs` 实现 `.desktop` 解析与 `extract_exec_key` + 单元测试
- **目标**：实现零依赖的 `.desktop` 单条目解析与匹配键推导（`StartupWMClass > Exec > desktop_id`），覆盖全部边界坑。
- **新建/修改文件**：
  - 新建 `xime-rs/src/settings/apps.rs`
  - 修改 `xime-rs/src/settings/mod.rs`（仅加 `pub(crate) mod apps;`）
- **关键函数 / 类型**：
  - `pub(crate) enum AppSource { CurrentFocus, Remembered, Desktop }`
  - `pub(crate) struct AppEntry { pub key: String, pub display_name: String, pub subtitle: String, pub search_blob: String, pub source: AppSource }`
  - `pub(crate) fn extract_exec_key(exec: &str) -> Option<String>`
  - `pub(crate) fn parse_desktop_str(desktop_id: &str, content: &str, prefer_zh: bool) -> Option<AppEntry>`
  - `fn normalize_desktop_id(desktop_id: &str) -> Option<String>`（剥离 `.desktop` 与末尾 `._[0-9a-f]{16,}` 后走 `app_mode::normalize`）
- **单测要求（英文 `snake_case`）**：
  - `startup_wm_class_wins_over_exec_and_id`
  - `exec_strips_env_pkexec_quotes_and_field_codes`
  - `exec_strips_appimage_and_sh_suffix_before_normalize`
  - `exec_extracts_flatpak_and_snap_app_id`
  - `exec_shell_wrapper_falls_back_to_desktop_id`
  - `desktop_parser_ignores_desktop_action_section`
  - `desktop_parser_skips_hidden_nodisplay_and_non_application`
  - `desktop_parser_prefers_zh_cn_name_and_keeps_english_in_search_blob`
  - `desktop_id_strips_telegram_hash_suffix`

#### T1.2：在 `settings/apps.rs` 实现 `AppCatalog` 目录扫描、多源融合与相关性搜索 + 单元测试
- **目标**：完成 XDG/Flatpak/Snap 目录发现、去重融合当前焦点应用与 `app_mode` 记忆、以及分级相关性搜索和 `MAX_PICKER_RESULTS` 截断。
- **修改文件**：
  - `xime-rs/src/settings/apps.rs`
- **关键函数 / 类型**：
  - `pub(crate) const MAX_PICKER_RESULTS: usize = 20;`
  - `pub(crate) struct AppCatalog { entries: Vec<AppEntry> }`
  - `pub(crate) fn desktop_dirs_from(xdg_data_home: Option<&str>, xdg_data_dirs: Option<&str>, home: Option<&str>) -> Vec<PathBuf>`（纯函数便于单测）
  - `pub(crate) fn AppCatalog::load() -> AppCatalog`
  - `pub(crate) fn AppCatalog::from_sources(focus: Option<String>, remembered: Vec<(String, bool)>, desktop_dirs: &[PathBuf], prefer_zh: bool) -> AppCatalog`（可注入临时目录做全量单测）
  - `pub(crate) fn AppCatalog::search(&self, query: &str, limit: usize) -> (Vec<&AppEntry>, bool)`
- **单测要求（英文 `snake_case`）**：
  - `catalog_merges_focus_remembered_and_desktop_without_duplicates`
  - `catalog_filters_out_xime_settings_from_focus`
  - `catalog_skips_empty_stem_dot_desktop_file`
  - `catalog_search_ranks_exact_key_before_prefix_and_blob`
  - `catalog_search_respects_limit_and_reports_truncation`

#### Phase 1 验收命令（在 `xime-rs/` 下执行）
- **必须通过**：
  ```sh
  cargo test --workspace -- apps::tests
  cargo test --workspace
  ```
- **提交/回滚点**：T1.1、T1.2 各自提交，Phase 1 完结打 tag `app-picker-phase1`；失败回退 `git reset --hard p2-complete`。
- **风险**：`.desktop` 含非法 UTF-8 字节时应用 `std::fs::read` + `String::from_utf8_lossy`（不要用 `read_to_string` 丢掉整个有效文件或 panic）。

---

### Phase 2：表格 Upsert 去重与设置窗口键盘能力扩展

#### 前置条件
- 与 Phase 1 零依赖（可与 Phase 1 并行，顺序执行时放在 Phase 1 之后）。

#### T2.1：`settings/model.rs` `parse_app_table` 重复 `pattern` 去重（Upsert）
- **目标**：避免通过选择器或手工反复添加同一程序名在 `config.ini` 产生重复行。
- **修改文件**：
  - `xime-rs/src/settings/model.rs`
- **关键函数 / 类型**：
  - `parse_app_table(rows: &[Vec<String>]) -> Result<Vec<AppRule>, String>`：用 `BTreeMap<String, bool>`（自动按 `pattern` 排序且后写入覆盖先写入）替代 `Vec::push + sort_by`；
- **单测要求**：
  - 新增 `parse_app_table_deduplicates_pattern_keeping_latest_mode`，确认既有 `settings::model::tests` 与 `settings::view_slint::tests` 全部通过。

#### T2.2：`settings/window.rs` 扩展键盘映射（方向键/编辑键）与键盘切页 / `XIME_SETTINGS_PAGE`
- **目标**：为程序选择器与纯键盘操作（含 `ydotool` 真机验收）打通方向键、编辑键与页签切换。
- **修改文件**：
  - `xime-rs/src/settings/window.rs`
- **关键函数 / 类型**：
  - 将 `key_to_text(key: u32, shift: bool) -> Option<char>` 升级为 `key_to_slint_text(key: u32, shift: bool) -> Option<slint::SharedString>`（保留字符映射，补充 evdev `103=UpArrow`、`108=DownArrow`、`105=LeftArrow`、`106=RightArrow`、`102=Home`、`107=End`、`111=Delete`）；
  - `Win::run()`：支持 `XIME_SETTINGS_PAGE` 环境变量指定初始页（与 `view_slint.rs:79` 对齐）；
  - `Win::on_keyboard()`：在 `self.ctrl` 分支新增 `key == 2/3/4`（`Ctrl+1/2/3`）切换 `ui.set_current(0/1/2)`（仅在 `0..groups.row_count()` 范围内）。
- **单测要求**：
  - 更新原有 `window::tests` 并新增 `arrow_and_edit_keys_map_to_slint_special_keys`。

#### Phase 2 验收命令（在 `xime-rs/` 下执行）
- **必须通过**：
  ```sh
  cargo test --workspace -- settings::model::tests
  cargo test --workspace -- settings::window::tests
  cargo test --workspace
  ```
- **提交/回滚点**：T2.1、T2.2 各自提交，打 tag `app-picker-phase2`；失败回退 `git reset --hard app-picker-phase1`。
- **风险**：Slint `Key::UpArrow` 等转 `SharedString` 的写法需按当前 `Cargo.lock` 中 Slint 1.x 的实际 API 核对（`slint::platform::Key::UpArrow.into()`，**执行时确认**编译通过）。

---

### Phase 3：Slint 程序选择器 UI 与 `view_slint` / `window` 完整接线

#### 前置条件
- 必须完成 **Phase 1（T1.1–T1.2）** 与 **Phase 2（T2.1–T2.2）**。

#### T3.1：更新 `ui/settings.slint` 与 `ui/all.slint` 增加程序选择器组件与顶层状态
- **目标**：在 Slint 层实现内联搜索选择器 UI、组件定义与键盘事件转发，同时不破坏任何现有测试与布局。
- **修改文件**：
  - `xime-rs/ui/settings.slint`
  - `xime-rs/ui/all.slint`
- **关键符号 / 改动**：
  - `all.slint`：`import` 并 `export` 新增的 `AppCandidate`；
  - `settings.slint`：
    - 顶部导出 `export struct AppCandidate { key: string, name: string, detail: string, configured: bool }`；
    - 在 `FieldRow` 之前定义 `component PickerItem inherits Rectangle`（显示 `name` + `key` + `detail` + 已配置标记，支持 `selected` 高亮与点击回调）；
    - `SettingsWindow` 新增顶层解耦属性：`picker-open`、`picker-query`、`picker-mode`、`picker-items`、`picker-selected`、`picker-truncated`，以及回调 `picker-toggle()`、`picker-query-changed(string)`、`picker-move(int)`、`picker-select(int)`、`picker-confirm()`、`picker-close()`；
    - `FieldRow`（`f.kind == 2`）接收双向绑定 `picker-open` / `picker-query` / `picker-mode` 与只读 `picker-items` / `picker-selected` / `picker-truncated`，用 `FocusScope` 处理 `UpArrow`/`DownArrow`/`Return`/`Escape`，在「新增一行」右侧加 `▾` 展开按钮、下方用 `if picker-open : Rectangle { Flickable { for item[idx] in picker-items: PickerItem { ... } } }` 展示候选列表；
    - 保证 `TextInput` 与占位 `Text` 均设 `height: parent.height; vertical-alignment: center;`。
    - **可选便捷项**：`SettingsWindow` 暴露 `callback focus-picker-input()` 或在 `FieldRow` 切到 Page 1 时按需把焦点给 `name-input`（便于纯键盘操作与 `ydotool` 验收）。

#### T3.2：`settings/view_slint.rs` 实现 `PickerState` 懒加载、命令分发与 `TableAdd` Upsert
- **目标**：把 `AppCatalog` 接入 Slint UI，实现搜索过滤（不重建 `groups`）、高亮移动与确认入表。
- **修改文件**：
  - `xime-rs/src/settings/view_slint.rs`
- **关键函数 / 类型**：
  - 扩展 `pub(crate) enum Cmd`：新增 `PickerToggle`、`PickerQuery(String)`、`PickerMove(i32)`、`PickerSelect(i32)`、`PickerConfirm`、`PickerClose`；
  - 新增 `pub(crate) struct PickerState`：
    - `pub(crate) fn new() -> PickerState`（不扫盘）
    - `pub(crate) fn with_catalog(catalog: AppCatalog) -> PickerState`（供离屏测试注入确定性目录，不依赖宿主机安装的软件！）
    - `pub(crate) fn handle(&mut self, cmd: &Cmd, ui: &SettingsWindow, ctl: &mut dyn Controller) -> Option<bool>`（返回 `None` 表示非 picker 命令交由原 `exec`；返回 `Some(model_changed)` 表示已处理，`model_changed == false` 时**不调 `push_model`** 避免丢焦点！）；
    - `pub(crate) fn sync_configured(&self, ui: &SettingsWindow, ctl: &dyn Controller)`（当 `[apps]` 表格增删后同步刷新列表中的 `configured` 标记）；
  - 更新 `wire_callbacks` 绑定 6 个新回调到命令队列；
  - 更新 `exec` 中的 `Cmd::TableAdd`：已有同 `pattern`（不区分大小写）时原地替换 `mode`（upsert），不再盲目 `rows.push`。

#### T3.3：`settings/window.rs` 接入 `PickerState` 与 `Esc` 优先级拦截
- **目标**：在真实 Wayland 设置窗口事件循环中驱动 `PickerState`，并确保选择器打开时按 `Esc` 只关闭选择器而非关闭设置窗。
- **修改文件**：
  - `xime-rs/src/settings/window.rs`
- **关键改动点**：
  - `Win::main_loop` 初始化 `let mut picker = PickerState::new();`（或 `Win::run` 传入）；
  - 在 `main_loop` 命令循环中：先交 `picker.handle(&c, ui, ctl)`；若返回 `Some(true)` 则刷新 `push_model` + `close_armed = false`；若返回 `Some(false)` 仅 `window.request_redraw()`（**不调 `push_model`**）；若返回 `None` 走原有 `exec(c, ctl)` + `push_model` + `picker.sync_configured(ui, ctl)`；
  - `Win::on_keyboard` 处理 `key == 1`（`KEY_ESC`）：
    - 若 `ui.get_picker_open()` 为 `true`：推送 `Cmd::PickerClose`（或调用 `picker` 收起）并立即 `return Ok(true)`，**绝不触发 `try_close()`**；
    - 否则保持原有 `try_close()` 逻辑；
  - `Ctrl+S`（`key == 31`）与 `Ctrl+1/2/3` 切页时若 `ui.get_picker_open()` 为 `true` 则先收起选择器。

#### Phase 3 验收命令（在 `xime-rs/` 下执行）
- **必须通过**：
  ```sh
  cargo test --workspace
  cargo build --release
  XIME_SETTINGS_PAGE=1 XIME_SETTINGS_SHOT=/tmp/xime-settings-p1.ppm ./target/release/xime --settings
  ls -lh /tmp/xime-settings-p1.ppm
  ```
- **预期结果**：
  - `cargo test --workspace` 全过、0 warning（特别确认 `settings::view_slint::pointer::*` 3 项全绿）；
  - 离屏渲染 `XIME_SETTINGS_PAGE=1` 正常输出 PPM 图片（可 `convert /tmp/xime-settings-p1.ppm /tmp/xime-settings-p1.png` 肉眼确认「新增一行」与 `▾` 按钮排版无错位、文字垂直居中）。
- **提交/回滚点**：T3.1 → T3.2 → T3.3 逐项提交，打 tag `app-picker-phase3`；失败回退 `git reset --hard app-picker-phase2`。
- **风险**：
  - Slint 编译器报错最常见原因是 `all.slint` 漏导 `AppCandidate`、或 `PickerItem` 定义在 `FieldRow` 之后、或 `for` 里写了 `if`；T3.1 必须先单独 `cargo check` 过 Slint 编译。
  - `TextInput` 在 `FocusScope` 内是否会把 `UpArrow`/`DownArrow`/`Return` 吞掉不冒泡给 `FocusScope`？**执行时确认**：实测 Slint 1.19 `TextInput` 的按键处理顺序，若 `TextInput` 吞掉 `Return` 则用 `TextInput.accepted()` 回调触发 `picker-confirm`，`UpArrow`/`DownArrow` 若被吞则由 `FocusScope` 或 `window.rs` 兜底（优先让离屏 `dispatch_event` 测试验证真实 Slint 行为！）。

---

### Phase 4：离屏 Slint 键盘/指针测试、文档与真机验收

#### 前置条件
- 必须完成 **Phase 3（T3.1–T3.3）**。

#### T4.1：在 `settings/view_slint.rs` 补充离屏 `Window::dispatch_event` 键盘与指针交互测试
- **目标**：不依赖宿主指针注入，在单测进程内用 `MinimalSoftwareWindow` + `Window::dispatch_event` 全链路验证程序选择器的键盘与鼠标交互。
- **修改文件**：
  - `xime-rs/src/settings/view_slint.rs`
- **新增测试（英文 `snake_case`，注入确定性 `AppCatalog`，不依赖宿主机应用）**：
  - `picker_search_filters_and_enter_adds_normalized_key`：通过 `PickerState::with_catalog` 注入模拟目录（含 Konsole / VS Code / 微信），输入查询词 → `PickerMove(1)` → `PickerConfirm` → 断言 `[apps]` 写入正确归一化 `key` 且 `dirty == true`、保存写回 `config.ini`；
  - `picker_reselecting_existing_app_updates_mode_without_duplicate`：选中已存在的 `konsole` 并切换为 `zh`，断言规则表不增加重复行且模式更新为 `zh`；
  - `picker_manual_wildcard_fallback_still_works`：输入 `code*`（无精确应用条目）按 Enter / 点击添加，断言 `code*` 正常入表；
  - `picker_keyboard_events_via_dispatch_event`：使用 `WindowEvent::KeyPressed` 真实派发字符、`Key::DownArrow`、`Key::Return`、`Key::Escape`，验证焦点不丢失、Esc 只收起选择器不产生 `Cmd::Close`；
  - `picker_pointer_click_selects_candidate_row`：在离屏 `720x620` 渲染 Page 1 并展开选择器后，用 `click()` 真实点击候选行，断言发出 `Cmd::PickerSelect` 并正确入表。

#### T4.2：更新文档、版本抬位建议与全链路真机验收
- **目标**：同步文档说明，完成真机键盘通道 + 截图全链路验收，按需抬位发布 `0.7.0`。
- **修改文件**：
  - `README.md`、`xime-rs/README.md`（在设置页章节补充「程序选择器：自动拉取应用列表、搜索选中、保留手动通配符」）
  - （**执行时确认**）验收全部通过后执行 `sh scripts/bump-version.sh --minor` 将版本由 `0.6.0` 抬至 `0.7.0` 并同步提交 `Cargo.toml` + `Cargo.lock`。

#### Phase 4 验收命令（在 `xime-rs/` 下执行）
- **必须通过**：
  ```sh
  cargo test --workspace --release
  cargo check --features embed-data --tests
  ./build.sh
  ls -lh target/release/xime dist/
  ```
- **提交/回滚点**：T4.1 → T4.2 分别提交，全量真机验收通过后打 tag `app-picker-complete`（或随 0.7.0 发布 commit）。

---

## 七、并行 / 串行依赖图与最小可合并切片

### 7.1 并行 / 串行依赖图

```mermaid
flowchart TD
    PRE["执行前检查（p2-complete 基线 + cargo test 全绿）"]

    subgraph PH1["Phase 1: .desktop 解析与程序目录"]
        T11["T1.1 apps.rs .desktop 解析 + extract_exec_key + 单测"]
        T12["T1.2 AppCatalog 扫描/融合/排序/截断 + 单测"]
        T11 --> T12
    end

    subgraph PH2["Phase 2: Upsert 去重与窗口键盘扩展"]
        T21["T2.1 model.rs parse_app_table 去重 + 单测"]
        T22["T2.2 window.rs 方向键/编辑键 + XIME_SETTINGS_PAGE + Ctrl+1/2/3"]
    end

    subgraph PH3["Phase 3: Slint UI 与事件循环接线"]
        T31["T3.1 ui/settings.slint + all.slint 选择器 UI"]
        T32["T3.2 view_slint.rs PickerState + Cmd::Picker* + Upsert"]
        T33["T3.3 window.rs 接入 PickerState + Esc 优先拦截"]
        T31 --> T32 --> T33
    end

    subgraph PH4["Phase 4: 离屏测试、文档与真机验收"]
        T41["T4.1 view_slint.rs dispatch_event 键盘/指针测试"]
        T42["T4.2 文档更新 + 真机键盘截图验收 + 发布 0.7.0"]
        T41 --> T42
    end

    PRE --> T11
    PRE --> T21
    PRE --> T22
    T12 --> T32
    T21 --> T32
    T22 --> T33
    T31 --> T32
    T33 --> T41
```

**可并行组**：
- `Phase 1`（`T1.1` → `T1.2`）与 `T2.1`（`model.rs`）、`T2.2`（`window.rs`）、甚至 `T3.1`（`ui/settings.slint` + `ui/all.slint`）文件完全不相交，可并行推进。
- **强串行点**：`T3.2` 需等待 `T1.2`、`T2.1`、`T3.1`；`T3.3` 需等待 `T2.2` 与 `T3.2`；`T4.1` 需等待 `T3.3`。

### 7.2 最小可合并切片（独立 PR 建议）

| 切片 | 涵盖任务 | 独立合入价值 | 风险等级 |
|---|---|---|---|
| **Slice 1（PR 1）** | `T1.1–T1.2` + `T2.1–T2.2` | 落地纯 Rust 程序目录解析器、`[apps]` 去重与设置窗方向键/切页支持，UI 外观零变化 | 极低 |
| **Slice 2（PR 2）** | `T3.1–T3.3` + `T4.1` | 上线设置页内联程序选择器全功能 + 离屏键盘/指针自动化测试 | 中（需验证 Slint 布局与焦点） |
| **Slice 3（PR 3）** | `T4.2` | 文档对齐、真机全链路按键截图验收与 `0.7.0` 打包发版 | 低 |

---

## 八、测试与真机验收步骤（严格遵守 MEMORY.md 验证纪律）

> **本机验证纪律**：
> - 所有 GUI 进程一律经 `~/.local/bin/xime-unit-run <name> <cmd...>` 启动（沙箱 `/dev/shm` 与宿主隔离，直接起 GUI 会静默无画面）；
> - 本机指针注入坐标不可靠（`MEMORY.md` L123-128），**真实点击控件用离屏 `Window::dispatch_event`（T4.1）覆盖，真机验收全程使用键盘通道**：`export YDOTOOL_SOCKET=/run/user/1000/.ydotool_socket` + `ydotool type` / `ydotool key`；
> - 截图用 `spectacle -b -n -d 1 -o <file>.png`，并用 `convert <file>.png -crop WxH+X+Y +repage -resize 200% <crop>.png` 放大检查文字居中、高亮条与候选条。

### 8.1 自动化测试层（无桌面依赖）
1. **解析与排序纯单测**（T1.1 / T1.2）：覆盖全部 11 类 `.desktop` 坑点、三源合并排序与截断；
2. **模型去重单测**（T2.1）：验证重复添加同一程序名不写重复行；
3. **Slint 离屏 `dispatch_event` 测试**（T4.1）：覆盖真实指针点击候选行 + 键盘输入/上下移动/回车选中/Esc 关列表/手动 `code*` 兜底，且既有 3 个 `mod pointer` 回归全绿；
4. **离屏 PPM 截图检查**（Phase 3）：`XIME_SETTINGS_PAGE=1 XIME_SETTINGS_SHOT=/tmp/settings-p1.ppm ./target/release/xime --settings`，转 PNG 检查输入框文字垂直居中与按钮排版。

### 8.2 真机键盘通道端到端验收（打开设置页 → 搜索 → 选中 → 保存 → 切到应用验证）
1. **备份配置**：备份 `~/.config/xime/config.ini` 与 `~/.local/state/xime/app-modes.tsv`，先 `xime --clear-app-modes` 清空测试干扰。
2. **安装待测构建**：`sh xime-rs/packaging/xime-install --no-build`（确保运行中 `xime --both` 与待测 `xime --settings` 同源）。
3. **启动设置页直达「按应用」页**：
   ```sh
   ~/.local/bin/xime-unit-run xime-settings-test env XIME_SETTINGS_PAGE=1 ~/.local/bin/xime --settings
   ```
   （若窗口未自动聚焦输入框，可用 `ydotool key 15:1 15:0`（Tab）或确保 Page 1 初始化时聚焦 `name-input`；等待 1 秒后截初始图 `/tmp/picker-1-open.png`）。
4. **搜索与键盘导航**：
   - `ydotool type 'kon'` → 等待 0.5 秒 → 截图 **`/tmp/picker-2-search.png`**（肉眼核验：候选列表展开、无遮挡、文字垂直居中、Konsole 与匹配键 `konsole` 清晰可见）；
   - `ydotool key 108:1 108:0`（`KEY_DOWN`）→ `ydotool key 103:1 103:0`（`KEY_UP`）→ 截图 **`/tmp/picker-3-nav.png`**（验证高亮条跟随移动，输入框焦点未丢失）；
   - 测试 `Esc` 不关窗：`ydotool key 1:1 1:0`（`KEY_ESC`）→ 截图 **`/tmp/picker-4-esc.png`**（验证列表已收起但设置窗口仍在！）；
   - 再次按 `KEY_DOWN` 展开列表（或重输 `kon`）→ `ydotool key 28:1 28:0`（`KEY_ENTER`）选中 `konsole` 加入 `[apps]` 表 → 截图 **`/tmp/picker-5-added.png`**（验证 `konsole` 已出现在规则表且底栏「保存」变为可用）；
   - `ydotool key 29:1 31:1 31:0 29:0`（`Ctrl+S` 保存）→ 等待 0.5 秒 → `ydotool key 1:1 1:0`（`Esc` 关窗）；
   - 核查 `~/.config/xime/config.ini` 的 `[apps]` 段已写入 `konsole = en` 且无重复行、原注释完好。
5. **切到目标应用真实打字验证热生效（不重启 `xime --both`）**：
   - 用 `xime-unit-run` 起不透明深色终端 `konsole --separate --profile xime-keytest -p tabtitle=KEYTEST`；
   - `ydotool type 'nihao'` → 截图 **`/tmp/picker-6-verify-app.png`**，确认直接输出英文 `nihao`（无中文候选框），证明从程序选择器选中保存到运行中 `xime` 热生效全链路打通！
6. **清理与还原**：关闭测试终端，还原备份的 `config.ini` 与 `app-modes.tsv`。

---

## 九、版本与发布建议

按 [`.workbuddy/memory/MEMORY.md`](../../.workbuddy/memory/MEMORY.md) 版本号约定（「有功能层面的更新就抬 minor，不是一律 +1 patch」）：

- **建议版本号**：`0.6.0` → **`0.7.0`**（「设置页程序选择器」是用户直接可感知的新功能）。
- **操作方式**：不要手改 `Cargo.toml`，全部验收通过后在 `xime-rs/` 执行：
  ```sh
  sh scripts/bump-version.sh --minor
  ./build.sh
  ```
  并将同步更新的 `xime-rs/Cargo.toml` 与 `xime-rs/Cargo.lock` 一并提交。

---

## 十、执行前检查清单、「待执行时确认」与现有不一致项

### 10.1 执行前检查清单
- [ ] 确认 `git status -sb` 干净，`HEAD` 为 `3e9cebb`（`tag: p2-complete`，v0.6.0）。
- [ ] 在 `xime-rs/` 跑通 `cargo test --workspace --release` 基线（0 warning）。
- [ ] 确认本机 `xime-unit-run`、`/run/user/1000/.ydotool_socket`、`ydotool`、`spectacle`、`convert`、`xime-keytest` konsole profile 均就绪。
- [ ] 严守编码纪律：所有新函数/测试名一律英文 `snake_case`；不碰 `wayland-ime/`；不引入新 crate；不改 `Cargo.toml` 中 `[package]` 之前的版本行。

### 10.2 「待执行时确认」清单
1. **[T3.1 / T3.2] 选中候选项的交互行为二选一**：
   - **方案 A（推荐）**：点击或按 `Enter` 直接以当前 `picker-mode`（默认 `en`）将匹配键写入/更新 `[apps]` 表，并清空搜索框、收起列表（步数最少，1 键完成）；
   - **方案 B**：点击或按 `Enter` 先把 `key` 填入输入框并收起列表，用户可再切中/英或改通配符后再点「添加」。
   - 执行 T3.1 前确认最终交互偏好。
2. **[T3.1] `TextInput` 与 `FocusScope` 对 `Return` / `UpArrow` / `DownArrow` 的事件冒泡**：
   - Slint 1.19 中单行 `TextInput` 有内置 `accepted()` 回调；执行时确认 `Return` 是走 `TextInput.accepted()` 还是 `FocusScope.key-pressed`，以及 `Flickable` 的编程滚动属性名（`viewport-y`）。
3. **[T1.2] `MAX_PICKER_RESULTS` 默认上限**：默认建议 `20` 条，若软件渲染在 `30` 条下依然无感可按实测微调。
4. **[T1.2] 是否在选择器中屏蔽 `xime` / `xime-settings` 自身**：建议焦点来源必屏蔽 `xime-settings`，`.desktop` 源中 `xime.desktop` 已带 `NoDisplay=true` 自动过滤，确认 `xime-settings.desktop` 是否也过滤。
5. **[关联修补] 是否顺带修复下面 10.3 中发现的 `settings/mod.rs:194`（诊断页焦点应用恒空）与 `settings/model.rs:209`（改回默认值不写回 `config.ini`）**：建议另开独立 bugfix commit 或在执行时由协调者确认是否一并带入。
6. **[T4.2] 是否随本功能立即抬位发布 `0.7.0`**。

### 10.3 发现的现有设置页文档 / 代码不一致清单

抽查当前 `3e9cebb` 源码发现以下 6 处不一致或潜在缺陷，执行者需提前知悉：

| # | 位置 | 现状 / 不一致描述 | 影响与处理建议 |
|---|---|---|---|
| 1 | [`xime-rs/src/settings/mod.rs:194-197`](../../xime-rs/src/settings/mod.rs) vs [`schema.rs:154-156`](../../xime-rs/src/settings/schema.rs) | `collect_diag` 调用 `app_name::last()` 读本进程内存缓存；但 `xime --settings` 是独立子进程，从未跑过 `org.xime.Focus`，因此「诊断 → 当前焦点应用」永远显示「还没收到」 | 本计划的 `apps.rs` 获取当前焦点应用**必须**改调 `app_name::remote_pushed().ok().flatten().or_else(app_name::current)`（并过滤 `xime-settings`）；建议另修或顺手修 `collect_diag`（执行时确认） |
| 2 | [`xime-rs/src/settings/model.rs:209-228`](../../xime-rs/src/settings/model.rs) | `SettingsDoc::save()` 把当前值与 `Settings::default()`（而非 `self.baseline`）比较决定是否 patch；导致用户**删除最后一条 `[apps]` 规则**（变为默认空列表）或把 `layout` 从 `vertical` 改回 `horizontal` 时，**不会写回 `config.ini`**！ | 高危隐蔽 bug！尤其影响设置页删空 `[apps]` 规则；列为待确认是否顺手将比较基准改为 `self.baseline` |
| 3 | [`xime-rs/src/settings/view_slint.rs:413-423`](../../xime-rs/src/settings/view_slint.rs) & [`model.rs:309-317`](../../xime-rs/src/settings/model.rs) | `Cmd::TableAdd` 与 `parse_app_table` 均未对重复 `pattern` 去重，添加同名应用会写出两行冲突规则 | 已纳入本计划 **T2.1** 与 **T3.2**（改为 upsert 去重） |
| 4 | [`xime-rs/src/settings/window.rs:722-783`](../../xime-rs/src/settings/window.rs) | 协议层 `key_to_text` 未映射任何方向键与 Delete/Home/End，且 `on_keyboard` L601 直接用 `Esc` 触发 `try_close()` 不经 Slint | 已纳入本计划 **T2.2** 与 **T3.3** 修正 |
| 5 | [`xime-rs/ui/settings.slint:91-94`](../../xime-rs/ui/settings.slint) vs [`window.rs:254-260, 509`](../../xime-rs/src/settings/window.rs) | `settings.slint` 头部注释写着「为什么不靠合成器画（标题栏）」，但实际代码已接入 `zxdg-decoration` 并在 `custom-titlebar` 为 `false` 时隐藏自绘标题栏 | 仅注释过时，开发时勿被误导 |
| 6 | [`xime-rs/src/settings/schema.rs:96`](../../xime-rs/src/settings/schema.rs) | `THEME` 字段 `help` 写着「也可以填 fcitx5 主题名，按 Finder 里能找到的那个名字」，但控件实际是 2 项分段按钮（浅色/深色）不可输入，且使用了 macOS 术语「Finder」 | 与程序选择器无关，仅作备忘，后续文案整理时可修正 |
