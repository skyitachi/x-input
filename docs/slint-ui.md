# 候选窗 UI：从手写软光栅迁移到 Slint

分支：`feat/slint-ui`。这个分支**放弃了 master 的「零动态依赖」前提**——按需求改用
Slint 画候选窗。输入法协议层（harness、按键路由、解码引擎、wl_shm 上传）完全不变，
替换的只是「候选条长什么样、由谁画」这一层。

## 1. 为什么这样切

master 的候选窗是手写软光栅：`font.rs`（构建期烘焙 8bpp 字形图集）+
`render.rs`（ARGB8888 圆角/字形叠加）+ `popup.rs`（三种布局度量）。代价是
字号、圆角、配色、布局全部硬编码在 Rust 里，改一个间距要重编译，字形也只覆盖
图集里的 7536 个。

Slint 把这一整层换成声明式 UI：

- 布局、间距、圆角、配色写在 `xime-rs/ui/candidate.slint`；
- 字形交给 Slint 软件渲染器 + 系统字体（不再依赖自建图集）；
- 改样式只改 `.slint`，由 `build.rs` 在编译期转成 Rust。

## 2. 关键约束：Slint 只当渲染器，不当窗口系统

Wayland 下候选窗**不能**是普通 `xdg_toplevel`：它必须挂在
`zwp_input_popup_surface_v2` 上，位置由合成器贴着光标决定，而且不能抢焦点。
Slint 自带的 winit/femtovg 后端在这里都不能用。

所以这里只取 Slint 的**软件渲染器**（`renderer-software` feature），把界面画进
一块内存缓冲，再把像素交给现有的 `wl_shm` popup 流程：

```
slint .slint 布局
   → MinimalSoftwareWindow (软件光栅)
   → 预乘 RGBA8 缓冲
   → 扫描 alpha 求内容包围盒（裁掉留白）
   → PremultipliedRgbaColor → ARGB8888
   → Shm::upload → wl_shm buffer
   → zwp_input_popup_surface_v2.attach + commit
```

Cargo 侧：`slint` 关掉 default-features，只开 `std` + `renderer-software` +
`compat-1-18`（1.19+ 强制的前向兼容开关）；`slint-build` 必须保留默认 feature，
否则编译期嵌入的字体格式与运行时 renderer-software 对不上。

## 3. 尺寸的确定（踩过的坑）

`MinimalSoftwareWindow` **不会**根据内容自动撑开——它的 size 完全由 `set_size()`
驱动，初始是 0。两条错误路径都试过：

1. 读 `window.size()` → 初始 0 → 兜底成 1x1，渲染出空图；
2. 在 `.slint` 里导出 `panel.preferred-width` → 对含 `for` 循环的布局求值不可靠，
   实测给出 22px（实际内容宽约 378px）。

最终方案：固定分配逻辑 1024×128 的大画布渲染，然后**扫描 alpha 通道求非透明内容包围盒**。
panel 是不透明的圆角矩形，其余全透明，所以包围盒就是候选条本身。为此 `.slint` 里
panel 的宽高绑定到内容布局 `items.preferred-width/height`，避免背景铺满整个画布
（否则包围盒又是 1024×128）。缩放时逻辑画布不变，物理画布 = 逻辑 × scale。

## 4. HiDPI 缩放（适配各种分辨率）

Slint UI 按**逻辑像素**布局，再按设备缩放因子光栅化成**物理像素**，因此同一份
`.slint` 定义在不同 DPI 屏上视觉大小一致、且高分屏字体更锐利（矢量重绘，不是位图拉伸）。
整条链路分三段配合：

1. **scale 来源**（优先级从高到低）
   - 环境变量 `XIME_SCALE`（如 `XIME_SCALE=1.5`）：锁定后忽略合成器的值，便于覆盖/测试；
   - `wp_fractional_scale_v1.preferred_scale`：绑定到 popup surface，合成器按该 surface
     所在显示器报告分数缩放（值/120，支持 1.25/1.5/1.75），混合 DPI 多显示器下最准；
   - `wl_output.scale`：第一个 output 的整数缩放，回退用；
   - 都没有则 1.0。

2. **Slint 渲染**：`SlintUi::set_scale()` 向窗口派发 `ScaleFactorChanged` 事件，
   软件渲染器据此把字体/间距/圆角按 scale 放大；物理画布按 `ceil(逻辑×scale)` 分配，
   alpha 裁剪与 ARGB8888 输出都是物理像素。

3. **合成器侧**：仅当 scale≠1 时，通过 `wp_viewport.set_destination(逻辑宽, 逻辑高)`
   告诉合成器"物理 buffer 对应这么大的逻辑区域"。否则合成器会把 2x buffer 当成 2x
   逻辑尺寸，候选条在缩放屏上会放大一倍。scale=1 时完全不设 viewport，保持原行为。

运行时切换显示器导致 scale 变化时，`apply_scale()` 会同步 Slint 并用当前候选重绘一帧，
候选条尺寸立即跟随。**注意**：`wp_viewport` 与 `wp_fractional_scale_v1` 都是 staging 协议，
本机 Hyprland 支持（`--probe` 可见）；合成器不支持时静默回退到 scale=1 的 8-bit 路径。

缩放验证截图见 `xime-rs/docs/screenshots/scale-normalized.png`：scale 1.0/1.25/1.5/1.75/
2.0/3.0 六档物理尺寸 378→1134px，归一化到同宽后外观完全一致，证明是矢量重绘而非拉伸。

## 5. 改动文件

| 文件 | 作用 |
|---|---|
| `xime-rs/ui/candidate.slint` | 候选条声明式 UI（Theme 全局 + Chip 组件 + CandidateBar，横排/竖排/网格三形态） |
| `xime-rs/build.rs` | 编译期调用 `slint_build::compile` |
| `xime-rs/src/ui_slint.rs` | Slint 平台适配、软件渲染、alpha 裁剪、ARGB 转换、BMP 探针、`set_scale` 缩放、形态/主题映射（`reload` 热重载） |
| `xime-rs/src/main.rs` | `Xime` 持有 `Option<SlintUi>`；`popup_update` 按开关分流；scale 来源与 `apply_scale`；viewport destination |
| `xime-rs/src/proto.rs` | 新增 wl_output / fractional-scale / viewporter 的绑定与请求构造 |
| `xime-rs/Cargo.toml` / `Cargo.lock` | slint 1.19 + slint-build 1.19 依赖 |
| `xime-rs/.cargo/config.toml` | rsproxy 镜像（本机直连 crates.io 索引解析卡死） |

另外顺手修了一个既有 bug：`deactivate` 时没有把 `self.grab` 清零，导致重新
`activate` 时跳过重新抓取键盘，输入法再也收不到按键。这个 bug 与 Slint 无关，
但会掩盖候选窗的验证。

## 6. 使用与开关

```sh
cd xime-rs
cargo build --release

# 默认：Slint 渲染候选窗（scale 自动跟随合成器）
./target/release/xime --verbose

# 回退到手写 Canvas（对照 / 救急）
./target/release/xime --legacy-ui

# 锁定缩放（忽略合成器，便于测试/覆盖）
XIME_SCALE=2 ./target/release/xime --verbose

# 离屏校验 Slint 渲染（写 BMP，不需要合成器 / 输入法焦点）
./target/release/xime --ui-probe /tmp/slint.bmp nihao
#   → 402x38，6 条候选，棋盘格背景暴露圆角与透明区
# 形态/主题跟随 --popup / --popup-cols / --theme（离屏预览三种形态）
./target/release/xime --ui-probe /tmp/vertical.bmp nihao 1 --popup vertical
./target/release/xime --ui-probe /tmp/grid.bmp nihao 1 --popup grid --theme dark
# 指定缩放校验 HiDPI（物理尺寸按比例放大，外观一致）
./target/release/xime --ui-probe /tmp/slint2x.bmp nihao 2
#   → 756x76（正好 2x）

# 指定页码（第 4 参）预览翻页后的候选窗，走真实的 page_range 切片
./target/release/xime --ui-probe /tmp/page1.bmp yi 1 1
#   → 第 2 页（候选 7~12），序号从 1 重新编号
# --render-test 同样支持页码（第 3 参，因它没有 scale 参数）
./target/release/xime --render-test /tmp/page1.bmp yi 1
```

`--popup` / `--popup-cols` / `--theme` 对 Slint UI **已生效**：形态（横排/竖排/网格）、
列数、颜色、度量（圆角/间距/边框）都从主题映射进 `.slint`，配置热重载同步更新。

## 7. 验证结果

- **离屏渲染**：`--ui-probe nihao` 产出 402×38 BMP，6 个候选带序号、首项蓝色高亮、
  圆角背景贴合内容、文字清晰。三种形态均已验证：横排 402×38、竖排 82×262（9 条）、
  网格 210×94（3 列 3 行）；`--theme dark` 深色主题与 `--popup-cols` 列数均生效。
  与手写渲染（480×36）视觉一致，Slint 版字重略细、圆角略大。
- **运行时链路**：`XIME_SELFTEST=nihao` 触发 `engine.push_char → refresh →
  popup_update: 27 条 slint=true → commit "你好"`，证明 Slint 渲染路径在实际运行中
  被调用、引擎产出的候选送进了 Slint。
- **HiDPI 缩放**：`--ui-probe ... <scale>` 六档（1.0/1.25/1.5/1.75/2.0/3.0）物理尺寸
  378/472/567/662/756/1134 px，比例与 scale 吻合；归一化到同宽后外观完全一致
  （见 `docs/screenshots/scale-normalized.png`），证明字体是矢量按 scale 重绘。
  修复过一个初始化 bug：scale=1.0 时 `set_scale` 被"相同值跳过"短路导致缓冲未分配而 panic，
  已改为初始 scale 哨兵值 0.0 强制首次分配。
- **测试**：`cargo test --release` 52 项全过；release 编译通过（无警告）。
- **体积**：release 二进制 9.0MB → **15.9MB**（Slint + 字体栈 + 渲染器，+7MB）。
  这是放弃零依赖的直接代价。

## 8. 已知限制 / 未完成

- **端到端 popup 定位未在本机截到**：GTK4 探针与 xime 的 text-input-v3 握手会
  反复 `activate ↔ deactivate`，导致键盘 grab 不稳定，按键直接进应用、popup 不弹。
  这是 xime Wayland 前端的既有问题（master 的 `--inline-candidates` 绕开了它），
  不是 Slint 引入的。离屏渲染 + selftest 链路已分别验证两部分都正确。
- 网格形态的列宽按各行内容自适应，不做全局等宽对齐（Slint 的 GridLayout 要求
  列位置是编译期常量，动态列数只能退化为「竖排套横排」的嵌套布局）。
- `set_cursor_rect`（应用报告光标位置）事件仍未在 `on_im` 中处理，popup 定位完全
  依赖合成器的隐式行为。

## 9. X11 / DBus 前端也默认走 Slint

DBus 前端的自绘候选窗有两条后端，渲染链相同：`src/layer_popup.rs`（Wayland 会话，
`zwlr_layer_shell_v1` overlay 层，能压住启动器）与 `src/x11_popup.rs`（X11 会话或
合成器没有 layer-shell 时的回退，override-redirect 窗口）。两者与 Wayland 前端共用
同一套 `SlintUi`：默认启用 Slint 软件渲染，系统字体按 `XIME_SCALE`（layer 后端还
跟随 `wl_output.scale`）光栅化，产物仍是 ARGB8888 的 `Vec<u32>`，后续
`shm.upload` / `put_image` 完全不变。`XIME_POPUP_RENDER=canvas|legacy|atlas`
只作为显式 opt-out，回退到构建期烘焙的 8bpp 字形图集（`render::Canvas`，固定 18px）；
Slint 平台初始化失败时也会自动回退。因此两条路都不再需要开关就能获得与 Wayland
一致的形态、配色、序号和 HiDPI 缩放。

## 10. 备选评估：gpui（2026-12，0.3.0）

结论先给：**候选窗这条链接不了——Wayland 与 X11 两条后端都是「开窗能定位、运行期不能移动」**，
而候选窗每键都要跟着光标走。gpui 只适合不做位置跟随的窗口（设置面板、调试器）。
下面是源码级依据（crates.io 上的 `gpui` 0.3.0 / `gpui_platform_linux` 0.3.0，Apache-2.0，
2026-12-09 发布）。

### 10.1 它确实比预期强的地方

- 有 layer-shell：`WindowKind::LayerShell(LayerShellOptions)`，带 `namespace / layer /
  anchor / margin / exclusive_zone / keyboard_interactivity`，还专门导出
  `LayerShellNotSupportedError`（`gpui/src/platform/layer_shell.rs`）。
- 有 override-redirect：X11 后端 `override_redirect((kind == WindowKind::PopUp) as u32)`
  （`gpui_platform_linux/src/linux/x11/window.rs:518`），即 X11 窗口能在**创建时**按给定
  绝对坐标摆位、且不进 WM 管理。
- 尺寸可变：layer 窗口的 `resize()` 走 `set_size` + `commit` 再等 configure，和 xime
  现在的约束一致。位置可变——没有（见 10.2 ①）。

### 10.2 三个劝退点

**① 位置不能动，而候选窗每个键都要跟着光标走——两条后端都动不了。**
Wayland 侧：`LayerShellOptions.margin` 只在创建路径里 `set_margin` 一次
（`linux/wayland/window.rs:192`），运行期没有改 margin 的 API。
X11 侧更彻底：**公开 API 里根本没有「移动窗口」这个方法**——
`PlatformWindow` 只有 `bounds()` 取值（`platform.rs:690`）与 `resize(size)`
（`platform.rs:1315`），`Window` 侧同样只有 `bounds()` / `resize()`
（`window.rs:3541` / `3582`）；而 x11 的 `resize` 只发 width/height
（`linux/x11/window.rs:1482`，`ConfigureWindowAux::new().width().height()`）。
创建路径里那次 `configure_window(x, y)`（`x11/window.rs:591`）不是能力，只是绕开
「X + GNOME + Ubuntu 22 在默认位置渲染偏移」的补丁，位置至今只能在开窗那一刻定死。

xime 现在是「建一次面、每帧 `layer_set_margin`」（`crates/xime-wl/src/proto.rs`
request 3，`src/layer_popup.rs:560`）。换成 gpui 就得每次光标移动销毁并重建窗口：
Wayland 每次重建要 configure 往返（正是本项目记过的坑：尺寸一变就要
set_size → configure → ack → 挂缓冲），X11 每次重建要重开 GL 表面并换窗口 id。

**② 会抢 `WAYLAND_SOCKET`。**
gpui 后端 `take_wayland_socket_from_environment()` 会把 `WAYLAND_SOCKET` 里的 fd 取走
并 `remove_var`（`linux/wayland/client.rs:213`，`remove_var` 在 219 行，注释写明
「`LinuxPlatform::new` 在任何线程起来之前调用」）。这个 fd 在 KDE 下就是合成器传来的
**输入法席位**，xime 必须独占（所以 `Conn::connect_client()` 刻意忽略它另开连接）。
同进程嵌入要么抢走席位，要么依赖「先取 fd 再 remove_var」的时序 hack。

**③ 只有 GPU 渲染，没有软件光栅。**
生产路径是 `gpui_renderer_wgpu`（wgpu 31），headless 平台的 `draw()` 是空实现
（`linux/headless/window.rs:193 fn draw(&self, _scene: &Scene) {}`），拿不到可复用的
CPU 位图。Slint 的 `renderer-software` 恰好提供这一层，候选条 200×30 用它足够；
换 gpui 等于为了几十个像素引入 Vulkan/GL 上下文，无 GPU 的虚拟机（llvmpipe 或直接
初始化失败）首帧还要多几十毫秒。

### 10.3 另外两笔账

- 依赖：xime 现在 `Cargo.lock` 481 个包、release 二进制约 10 MB。gpui 这条链要加
  wgpu（naga/ash/gpu-allocator）、accesskit、`oo7`（Secret Service）、notify-rust、
  calloop、zed-xim 等，与「单包、无 keyring/portal 依赖」的定位冲突。
- 范式：gpui 是「App 独占主线程 + Entity/Element 树」，xime 是阻塞 poll 的协议循环；
  `ui_slint.rs` 1025 行要重写成 element 树，还得跨线程把每次按键的变化推给 UI 线程。

### 10.4 如果非要做，还剩哪两条路

原先想推「只换 `x11_popup.rs` 的绘制」当最省事的入口，查到 ① 之后这条不成立：
X11 的 `WindowKind::PopUp` 能给 override-redirect，但**同样没有运行期移动 API**，
候选窗跟着光标走这件事在 X11 侧一样做不到。于是只剩两条：

| 入口 | 工作量 | 能解决 / 不能解决 |
|---|---|---|
| 给上游补一个 `Window::set_bounds()`（顺带供 layer 的 margin 用） | 小（改动在 gpui 侧）+ 等版本 | 解决 ①；②（抢 `WAYLAND_SOCKET`）与 ③（只有 wgpu）仍在 |
| 不接热路径，只在独立进程里做**固定位置**窗口（设置面板、候选窗调试器） | 小 | 不需要每键移动，②③ 的影响都降到可接受 |

### 10.5 PoC 方案（待执行，尚未落地代码）

上一节的结论全部来自读源码。有三件事**只有真跑一次才能定**，所以列一份最小探针方案，
留待需要时照做。它不接进 `xime-rs`，只回答「值不值得继续」。

| 要验的事 | 为什么读代码定不了 |
|---|---|
| `WindowKind::PopUp` 在真实 X11/KWin 或 XWayland 下是否真 override-redirect | `override_redirect(1)` 只是创建参数，WM 是否仍接管（加装饰、抢焦点、参与 `_NET_CLIENT_LIST`）要现场看 |
| 首帧耗时与常驻内存 | 生产路径是 wgpu，后端取决于有无 GL 加速（本机 KVM / llvmpipe）。只能实测，不能估 |
| 运行期改尺寸的代价 | `Window::resize` 只发 width/height，而候选条宽度每键都变；现在 xime 还要同时挪 x 让右端不出屏——这条已知做不到（§10.2 ①），PoC 只测「只改尺寸」够不够用 |

#### 目录约定

放 `poc/gpui-popup/`，**不进 `xime-rs` 的 workspace**（其 `members` 只有 `.`、
`crates/xime-core`、`crates/xime-wl`）。理由是 gpui 会带来 wgpu / accesskit / `oo7` /
calloop 整条链，混进去会污染 `xime-rs/Cargo.lock`（现 481 包）并拖慢 `cargo test`。
`poc/` 自带 `Cargo.lock` 与 `.gitignore`（`/target`），验证完把目录删掉即可。

#### 最小骨架（API 取自 `gpui-0.3.0/examples/layer_shell.rs`）

```rust
// poc/gpui-popup/src/main.rs
use gpui::{
    App, Bounds, Context, Render, Size, Window, WindowBounds, WindowKind, WindowOptions,
    div, point, prelude::*, px, rgb,
};
use gpui_platform::application;
use std::time::Instant;

struct Probe { started: Instant }

impl Render for Probe {
    fn render(&mut self, _w: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let ms = self.started.elapsed().as_secs_f64() * 1e3;
        eprintln!("FIRST_FRAME_MS={ms:.1}");   // 只在首帧打一次，用 OnceLock 守着
        div().size_full().flex().items_center().justify_center()
            .bg(rgb(0x2f6feb)).child("xime gpui probe")
    }
}

fn main() {
    let started = Instant::now();
    application().run(move |cx: &mut App| {
        cx.open_window(WindowOptions {
            titlebar: None,
            focus: false,                                   // 候选窗不该抢焦点
            window_bounds: Some(WindowBounds::Windowed(Bounds {
                origin: point(px(100.), px(100.)),           // 屏内绝对坐标
                size: Size::new(px(200.), px(30.)),          // 与候选条同量级
            })),
            app_id: Some("xime-gpui-probe".into()),
            kind: WindowKind::PopUp,                        // X11 侧 -> override_redirect=1
            ..Default::default()
        }, |_, cx| cx.new(|_| Probe { started }))
          .detach_and_log_err(cx);
    });
}
```

`Cargo.toml` 只需两行依赖（`gpui = "0.3.0"`、`gpui_platform = "0.3.0"`），默认 feature
已含 `x11`/`wayland`；后端由 `GraphicalEnvironment::detect()` 从环境挑，要逼它走 X11 就
`env -u WAYLAND_DISPLAY ./target/release/gpui-popup`（其自测也是这么做的，
`linux/platform.rs:2203`）。

#### 观测项与采集命令

本机**没有 `xdotool` / `xwininfo`**，只有 `xprop`，命令按此写。

| 观测项 | 采集方式 |
|---|---|
| 是否 override-redirect | `xprop -root _NET_CLIENT_LIST` **不含**该窗口（被 WM 管才有）；`xprop -id <id>` 里**没有** `WM_STATE` |
| 是否压住其它窗口 | `xprop -root _NET_CLIENT_LIST_STACKING` 看它是否在末尾 |
| 窗口 id | `xprop -root -f _NET_CLIENT_LIST 32a` 列出后逐个 `xprop -id $id WM_CLASS` 找 `gpui-probe` |
| 首帧耗时 | 程序自打 `FIRST_FRAME_MS`（冷启动 = 首次运行，热启动 = 连跑第二次） |
| 常驻内存 | 5 s 后 `grep VmRSS /proc/<pid>/status` |
| 运行期改尺寸 | 骨架里加一条 500 ms 后连做 8 次 `window.resize()`（宽度在 200↔402 之间跳）看是否闪烁、是否丢内容；**移动位置不用测，公开 API 没有** |
| 依赖与体积 | `cargo tree \| wc -l`、`ls -l target/release/gpui-popup`、`time cargo build --release` |

#### 判据

| 结果 | 结论 |
|---|---|
| 真 override-redirect + `resize` 8 次无闪烁不丢内容 + 首帧 < 80 ms + RSS < 120 MB + 二进制 < 25 MB | 值得去给上游补 `set_bounds()`，补完再谈接 `x11_popup.rs`；`resize` 就闪烁则连这条路也断 |
| 首帧 > 200 ms、wgpu 初始化失败、或 `resize` 明显卡顿 | 放弃，维持 Slint 软件渲染 |

#### 它不能证明什么

PoC 跑通**不等于** Wayland 主路径可行：§10.2 的 ①（layer margin 运行期不可改）与
②（`LinuxPlatform::new` 里 `take_wayland_socket_from_environment()` 取走输入法席位，
`linux/platform.rs:329`）都还在。PoC 只覆盖 `--dbus` 前端在 X11 会话的那条回退链；
即使它在 `resize` 上表现良好，也还要等上游补 `set_bounds()` 才谈得上接。
