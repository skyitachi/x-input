//! 协议请求构造：把 wire 层收窄成一组具名函数。
//!
//! 每个函数对应 XML 里一个 request，opcode 都在注释里标明来源。
//! 这里只做编码，不持有状态——对象 ID 由调用方（main）管理。

use crate::wire::{Conn, Msg, DISPLAY_ID};
use std::io;
use std::os::unix::io::RawFd;

// 全局接口名（wl_registry.global 里出现的字符串）
pub const IFACE_COMPOSITOR: &str = "wl_compositor";
pub const IFACE_SHM: &str = "wl_shm";
pub const IFACE_SEAT: &str = "wl_seat";
pub const IFACE_INPUT_METHOD: &str = "zwp_input_method_manager_v2";
pub const IFACE_VIRTUAL_KEYBOARD: &str = "zwp_virtual_keyboard_manager_v1";
/// KWin 走的旧版输入法协议：没有 manager，直接就是一个 per-seat 的输入法对象，
/// 只在这条「由合成器拉起」的专用连接上出现（普通客户端看不到）。
pub const IFACE_INPUT_METHOD_V1: &str = "zwp_input_method_v1";
/// v1 的候选窗角色。v1 没有 input_popup_surface，候选窗靠它贴到光标旁边。
pub const IFACE_INPUT_PANEL: &str = "zwp_input_panel_v1";
pub const IFACE_OUTPUT: &str = "wl_output";
/// 桌面壳的 overlay 层。启动器、通知中心都在这一层，候选窗若不在这里就会被它们盖住。
pub const IFACE_LAYER_SHELL: &str = "zwlr_layer_shell_v1";
pub const IFACE_FRACTIONAL_SCALE: &str = "wp_fractional_scale_manager_v1";
pub const IFACE_VIEWPORTER: &str = "wp_viewporter";

// --- wl_output（事件解析用，wire 格式见 wayland.xml）
// event 3: scale(int factor) —— 整数缩放，since v2
// --- wp_fractional_scale_v1（事件解析用）
// event 0: preferred_scale(uint scale) —— scale × 120

// --- wl_display
pub fn get_registry(c: &mut Conn, id: u32) -> io::Result<()> {
    // request 1
    c.send(DISPLAY_ID, 1, Msg::new().new_id(id))
}

pub fn sync(c: &mut Conn, id: u32) -> io::Result<()> {
    // request 0
    c.send(DISPLAY_ID, 0, Msg::new().new_id(id))
}

// --- wl_registry
pub fn bind(
    c: &mut Conn,
    reg: u32,
    name: u32,
    iface: &str,
    version: u32,
    id: u32,
) -> io::Result<()> {
    // request 0: bind(name uint, id new_id) + 契约要求的接口名与版本
    c.send(
        reg,
        0,
        Msg::new().u32(name).string(iface).u32(version).new_id(id),
    )
}

// --- wl_compositor
pub fn create_surface(c: &mut Conn, comp: u32, id: u32) -> io::Result<()> {
    // request 0
    c.send(comp, 0, Msg::new().new_id(id))
}

pub fn create_region(c: &mut Conn, comp: u32, id: u32) -> io::Result<()> {
    // request 1
    c.send(comp, 1, Msg::new().new_id(id))
}

// --- wl_region
pub fn region_destroy(c: &mut Conn, region: u32) -> io::Result<()> {
    // request 0
    c.send(region, 0, &Msg::new())
}

// --- wl_shm
pub fn create_pool(c: &mut Conn, shm: u32, id: u32, fd: RawFd, size: i32) -> io::Result<()> {
    // request 0: create_pool(id new_id, fd fd, size int)
    c.send(shm, 0, Msg::new().new_id(id).fd(fd).i32(size))
}

// --- wl_shm_pool
#[allow(clippy::too_many_arguments)]
pub fn pool_create_buffer(
    c: &mut Conn,
    pool: u32,
    id: u32,
    offset: i32,
    w: i32,
    h: i32,
    stride: i32,
    format: u32,
) -> io::Result<()> {
    // request 0
    c.send(
        pool,
        0,
        Msg::new()
            .new_id(id)
            .i32(offset)
            .i32(w)
            .i32(h)
            .i32(stride)
            .u32(format),
    )
}

// request 1
pub fn pool_destroy(c: &mut Conn, pool: u32) -> io::Result<()> {
    c.send(pool, 1, &Msg::new())
}

// --- wl_buffer
// request 0
pub fn buffer_destroy(c: &mut Conn, buffer: u32) -> io::Result<()> {
    c.send(buffer, 0, &Msg::new())
}

// --- wl_surface
pub fn surface_attach(
    c: &mut Conn,
    surf: u32,
    buffer: Option<u32>,
    x: i32,
    y: i32,
) -> io::Result<()> {
    // request 1: attach(buffer object, x int, y int)
    let b = buffer.unwrap_or(0);
    c.send(surf, 1, Msg::new().u32(b).i32(x).i32(y))
}

/// wl_surface.destroy（request 0，析构）
pub fn surface_destroy(c: &mut Conn, surf: u32) -> io::Result<()> {
    c.send(surf, 0, &Msg::new())
}

pub fn surface_damage(c: &mut Conn, surf: u32, x: i32, y: i32, w: i32, h: i32) -> io::Result<()> {
    // request 2
    c.send(surf, 2, Msg::new().i32(x).i32(y).i32(w).i32(h))
}

pub fn surface_commit(c: &mut Conn, surf: u32) -> io::Result<()> {
    // request 6
    c.send(surf, 6, &Msg::new())
}

pub fn surface_set_input_region(c: &mut Conn, surf: u32, region: u32) -> io::Result<()> {
    // request 5：默认输入区是整个 surface，候选窗不应吃鼠标事件，故设为空区
    c.send(surf, 5, Msg::new().u32(region))
}

pub fn surface_damage_buffer(
    c: &mut Conn,
    surf: u32,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
) -> io::Result<()> {
    // request 9（since v4）：按缓冲像素坐标标脏，比 surface 坐标更适合高 DPI
    c.send(surf, 9, Msg::new().i32(x).i32(y).i32(w).i32(h))
}

/// wl_surface.set_buffer_scale（request 8，since v1）：缓冲像素 = 逻辑尺寸 × scale。
/// 候选窗按 scale 渲染、再让合成器缩回去，HiDPI 下字形才不会糊。
pub fn surface_set_buffer_scale(c: &mut Conn, surf: u32, scale: i32) -> io::Result<()> {
    c.send(surf, 8, Msg::new().i32(scale))
}

// --- zwlr_layer_shell_v1（wlroots 的桌面壳协议，Hyprland / sway / river 都实现）
//
// 候选窗为什么必须用它：DBus 前端的应用（微信、WPS、Electron）在 Wayland 会话里
// 是 XWayland 客户端，xime 自绘的 X11 窗口落在「普通窗口」层，而启动器是全屏的
// overlay 层——层级低的永远在下，没有窗口规则能救。只有把候选窗自己送进 overlay
// 层，才谈得上「压住启动器」。

/// 层级：background=0, bottom=1, top=2, overlay=3
pub const LAYER_OVERLAY: u32 = 3;
/// 锚点位：top=1, bottom=2, left=4, right=8。
/// 只锚 top|left（不锚 right/bottom）时，合成器按 margin 摆放，等价于「绝对坐标」。
pub const ANCHOR_TOP: u32 = 1;
pub const ANCHOR_LEFT: u32 = 4;
/// 键盘交互：0=none。候选窗不吃键盘，否则会抢走应用焦点。
pub const KEYBOARD_NONE: u32 = 0;

// request 0: get_layer_surface(id new_id, surface object, output object, layer uint, namespace string)
pub fn layer_get_surface(
    c: &mut Conn,
    shell: u32,
    id: u32,
    surface: u32,
    output: u32,
    layer: u32,
    namespace: &str,
) -> io::Result<()> {
    c.send(
        shell,
        0,
        Msg::new()
            .new_id(id)
            .u32(surface)
            .u32(output)
            .u32(layer)
            .string(namespace),
    )
}

// --- zwlr_layer_surface_v1
// request 0: set_size(width uint, height uint)；0 表示「由合成器决定」
pub fn layer_set_size(c: &mut Conn, ls: u32, w: u32, h: u32) -> io::Result<()> {
    c.send(ls, 0, Msg::new().u32(w).u32(h))
}

// request 1: set_anchor(anchor uint)
pub fn layer_set_anchor(c: &mut Conn, ls: u32, anchor: u32) -> io::Result<()> {
    c.send(ls, 1, Msg::new().u32(anchor))
}

// request 2: set_exclusive_zone(zone int)
// 0 = 不占位，但会被别的独占区（顶栏、Dock）推走；-1 = 不占位也不被推走，
// 边距按输出边缘算。候选窗要贴着光标，必须用 -1，否则会被顶栏整体下压。
pub fn layer_set_exclusive_zone(c: &mut Conn, ls: u32, zone: i32) -> io::Result<()> {
    c.send(ls, 2, Msg::new().i32(zone))
}

// request 3: set_margin(top int, right int, bottom int, left int)
pub fn layer_set_margin(
    c: &mut Conn,
    ls: u32,
    top: i32,
    right: i32,
    bottom: i32,
    left: i32,
) -> io::Result<()> {
    c.send(ls, 3, Msg::new().i32(top).i32(right).i32(bottom).i32(left))
}

// request 4: set_keyboard_interactivity(interactivity uint)
pub fn layer_set_keyboard(c: &mut Conn, ls: u32, mode: u32) -> io::Result<()> {
    c.send(ls, 4, Msg::new().u32(mode))
}

// request 6: ack_configure(serial uint)。不 ack 的话合成器不会把 surface 映射出来。
pub fn layer_ack(c: &mut Conn, ls: u32, serial: u32) -> io::Result<()> {
    c.send(ls, 6, Msg::new().u32(serial))
}

// request 7: destroy（析构）
pub fn layer_destroy(c: &mut Conn, ls: u32) -> io::Result<()> {
    c.send(ls, 7, &Msg::new())
}

// --- wp_fractional_scale_manager_v1
pub fn get_fractional_scale(c: &mut Conn, mgr: u32, surf: u32, id: u32) -> io::Result<()> {
    // request 1: get_fractional_scale(id new_id, surface object)
    c.send(mgr, 1, Msg::new().new_id(id).u32(surf))
}

// --- wp_viewporter（opcode 1: get_viewport(id new_id, surface object)）
pub fn get_viewport(c: &mut Conn, mgr: u32, surf: u32, id: u32) -> io::Result<()> {
    c.send(mgr, 1, Msg::new().new_id(id).u32(surf))
}

// --- wp_viewport.set_destination（opcode 2: int width, int height）
pub fn viewport_set_destination(c: &mut Conn, vp: u32, w: i32, h: i32) -> io::Result<()> {
    c.send(vp, 2, Msg::new().i32(w).i32(h))
}

// --- zwp_input_method_manager_v2
pub fn im_get_input_method(c: &mut Conn, mgr: u32, seat: u32, id: u32) -> io::Result<()> {
    // request 0: get_input_method(seat object, input_method new_id)
    c.send(mgr, 0, Msg::new().u32(seat).new_id(id))
}

// --- zwp_input_method_v2
pub fn im_commit_string(c: &mut Conn, im: u32, text: &str) -> io::Result<()> {
    // request 0
    c.send(im, 0, Msg::new().string(text))
}

pub fn im_set_preedit(c: &mut Conn, im: u32, text: &str, begin: i32, end: i32) -> io::Result<()> {
    // request 1
    c.send(im, 1, Msg::new().string(text).i32(begin).i32(end))
}

/// request 3。serial 必须等于已收到的 done 事件计数，否则严格实现的合成器会丢弃本次状态。
pub fn im_commit(c: &mut Conn, im: u32, serial: u32) -> io::Result<()> {
    c.send(im, 3, Msg::new().u32(serial))
}

pub fn im_get_popup(c: &mut Conn, im: u32, id: u32, surface: u32) -> io::Result<()> {
    // request 4: get_input_popup_surface(id new_id, surface object)
    c.send(im, 4, Msg::new().new_id(id).u32(surface))
}

pub fn im_grab_keyboard(c: &mut Conn, im: u32, id: u32) -> io::Result<()> {
    // request 5
    c.send(im, 5, Msg::new().new_id(id))
}

/// 释放键盘 grab（`zwp_input_method_keyboard_grab_v2.release`，grab 对象上的 request 0）。
///
/// 为什么必须有：合成器只要还攥着这个 grab 对象，就会把**所有**键盘事件送进 grab，
/// 而不是送给当前焦点 surface。`deactivate` 只表示「这一轮输入法不再被需要」，
/// 并不保证合成器已经把这个对象销毁——Hyprland 0.56 就不会。
/// 于是焦点切到 Qt/DBus 应用（Omarchy 菜单、Quickshell）之后，按键继续进 grab：
/// 输入法这边已经 reset，又不消费这些键，字就直接蒸发了。
/// 表现为「启动器里完全打不出字，连英文字母都没有」。
pub fn im_grab_release(c: &mut Conn, grab: u32) -> io::Result<()> {
    // request 0: release (destructor)
    c.send(grab, 0, &Msg::new())
}

// --- zwp_virtual_keyboard_manager_v1
pub fn vk_create(c: &mut Conn, mgr: u32, seat: u32, id: u32) -> io::Result<()> {
    // request 0: create_virtual_keyboard(seat object, id new_id)
    c.send(mgr, 0, Msg::new().u32(seat).new_id(id))
}

// --- zwp_virtual_keyboard_v1
pub fn vk_keymap(c: &mut Conn, vk: u32, format: u32, fd: RawFd, size: u32) -> io::Result<()> {
    // request 0
    c.send(vk, 0, Msg::new().u32(format).fd(fd).u32(size))
}

pub fn vk_key(c: &mut Conn, vk: u32, time: u32, key: u32, state: u32) -> io::Result<()> {
    // request 1
    c.send(vk, 1, Msg::new().u32(time).u32(key).u32(state))
}

pub fn vk_modifiers(
    c: &mut Conn,
    vk: u32,
    depressed: u32,
    latched: u32,
    locked: u32,
    group: u32,
) -> io::Result<()> {
    // request 2
    c.send(
        vk,
        2,
        Msg::new()
            .u32(depressed)
            .u32(latched)
            .u32(locked)
            .u32(group),
    )
}

// ---------------------------------------------------------------- input-method v1
//
// KWin 6.6 只实现 v1（源码里只有 InputMethodV1Interface / InputMethodContextV1 / InputPanelV1），
// 所以 KDE 上想不靠 fcitx5 就必须走这套。它与 v2 的差别不是「少几个函数」，是模型不同：
//
//    v2                                  v1
//    get_input_method(seat) → im         registry 里直接就是 zwp_input_method_v1
//    im.activate → grab_keyboard(v2 对象) activate 事件带一个**合成器分配的 context id**
//    grab 的 key 事件里 keycode          grab 出来的是一个标准 wl_keyboard（keycode 一致）
//    不消费的键走 zwp_virtual_keyboard     不消费的键走 context.key()，keycode 原样转发
//    im.get_input_popup 做候选窗          zwp_input_panel_v1 的 overlay panel 做候选窗
//    done 事件累加 serial                 commit_state 事件给 serial，每个请求都要带上
//
// 最后一条是 v1 最容易踩的坑：commit_string / preedit_string 都带 serial，
// serial 来自 commit_state，过期会被合成器静默丢弃。

// --- zwp_input_method_context_v1
// request 0
pub fn ctx_destroy(c: &mut Conn, ctx: u32) -> io::Result<()> {
    c.send(ctx, 0, &Msg::new())
}

// request 1: commit_string(serial uint, text string)
pub fn ctx_commit_string(c: &mut Conn, ctx: u32, serial: u32, text: &str) -> io::Result<()> {
    c.send(ctx, 1, Msg::new().u32(serial).string(text))
}

// request 2: preedit_string(serial uint, text string, commit string)
//
// 注意第三参：wayland-protocols 的 XML 里写的是 `cursor`（int），但 **KWin 编译时
// 用的那份 XML 里是 `commit`（string）** —— libkwin 的协议签名表就是 "uss"，
// 按其 C++ 实现是 `preedit_string(serial, text, commit)`。发 int 会被服务端当成
// 长度为 0 的字符串，直接报 `NULL string received on non-nullable type` 并断连接。
// v1 前端的唯一现实目标就是 KWin，所以这里按 KWin 的 ABI 发。
pub fn ctx_preedit(
    c: &mut Conn,
    ctx: u32,
    serial: u32,
    text: &str,
    commit: &str,
) -> io::Result<()> {
    c.send(ctx, 2, Msg::new().u32(serial).string(text).string(commit))
}

// request 9: grab_keyboard(keyboard new_id wl_keyboard)
// 注意这个请求**只有一个参数**（没有 serial，v1 里是唯一这样的），
// 多塞一个 serial 会让合成器把 serial 当成 new_id，报
// "not a valid new object id (N), message grab_keyboard"。
// 拿到的就是标准 wl_keyboard：keymap 与 key 事件格式同 wl_keyboard。
pub fn ctx_grab_keyboard(c: &mut Conn, ctx: u32, id: u32) -> io::Result<()> {
    c.send(ctx, 9, Msg::new().new_id(id))
}

// request 10: key(serial uint, time uint, key uint, state uint)
// 参数与 wl_keyboard.key 完全一致，所以「未消费的键原样还回去」不需要虚拟键盘。
pub fn ctx_key(
    c: &mut Conn,
    ctx: u32,
    serial: u32,
    time: u32,
    key: u32,
    state: u32,
) -> io::Result<()> {
    c.send(
        ctx,
        10,
        Msg::new().u32(serial).u32(time).u32(key).u32(state),
    )
}

// request 11: modifiers(serial, depressed, latched, locked, group)
pub fn ctx_modifiers(
    c: &mut Conn,
    ctx: u32,
    serial: u32,
    depressed: u32,
    latched: u32,
    locked: u32,
    group: u32,
) -> io::Result<()> {
    c.send(
        ctx,
        11,
        Msg::new()
            .u32(serial)
            .u32(depressed)
            .u32(latched)
            .u32(locked)
            .u32(group),
    )
}

// --- zwp_input_panel_v1
// request 0: get_input_panel_surface(id new_id, surface object)
pub fn panel_get_surface(c: &mut Conn, panel: u32, surf: u32, id: u32) -> io::Result<()> {
    c.send(panel, 0, Msg::new().new_id(id).u32(surf))
}

// --- zwp_input_panel_surface_v1
// request 1: set_overlay_panel()
// overlay 面板由合成器摆在光标上方，这就是 v1 里的「候选窗贴光标」。
// （request 0 是 set_toplevel，用于整块软键盘，输入法用不上。）
pub fn panel_set_overlay(c: &mut Conn, psurf: u32) -> io::Result<()> {
    c.send(psurf, 1, &Msg::new())
}

// ---------------------------------------------------------------------------
// xdg-shell：设置页这类「普通应用窗口」用 v6 的核心部分
// ---------------------------------------------------------------------------
//
// 候选窗走 layer-shell（要贴光标、不能抢焦点），但设置页是个普通窗口：
// 要有标题栏、能被平铺、能被 Alt+Tab 选中，这些只有 xdg_toplevel 给。

pub const IFACE_XDG_WM_BASE: &str = "xdg_wm_base";
pub const IFACE_CURSOR_SHAPE: &str = "wp_cursor_shape_manager_v1";
pub const IFACE_DECORATION: &str = "zxdg_decoration_manager_v1";

// --- xdg_wm_base
// request 2: get_xdg_surface(id new_id, surface object)
pub fn xdg_get_surface(c: &mut Conn, wm: u32, id: u32, surface: u32) -> io::Result<()> {
    c.send(wm, 2, Msg::new().new_id(id).u32(surface))
}

// request 3: pong(serial uint)。收到 ping 不回，合成器会判定客户端无响应。
pub fn xdg_pong(c: &mut Conn, wm: u32, serial: u32) -> io::Result<()> {
    c.send(wm, 3, Msg::new().u32(serial))
}

// --- xdg_surface
// request 0: destroy
// 关窗时没显式调它：进程紧跟着就退出，断连接时合成器会自己回收。
// 留着是因为「设置页关掉后主窗口还在」这种多窗口场景会需要。
#[allow(dead_code)]
pub fn xdg_surface_destroy(c: &mut Conn, xs: u32) -> io::Result<()> {
    c.send(xs, 0, &Msg::new())
}

// request 5: move(seat object, serial uint)。由客户端发起拖动：
// 合成器接管这次拖动，直到按钮松开——不用自己算位移。
pub fn toplevel_move(c: &mut Conn, tl: u32, seat: u32, serial: u32) -> io::Result<()> {
    c.send(tl, 5, Msg::new().u32(seat).u32(serial))
}

// request 1: get_toplevel(id new_id)
pub fn xdg_get_toplevel(c: &mut Conn, xs: u32, id: u32) -> io::Result<()> {
    c.send(xs, 1, Msg::new().new_id(id))
}

// request 3: set_window_geometry(x int, y int, width int, height int)
// 告诉合成器哪块是「窗口内容」，阴影/圆角由它自己加。不设的话按整个缓冲算。
pub fn xdg_set_geometry(c: &mut Conn, xs: u32, x: i32, y: i32, w: i32, h: i32) -> io::Result<()> {
    c.send(xs, 3, Msg::new().i32(x).i32(y).i32(w).i32(h))
}

// request 4: ack_configure(serial uint)。不 ack 就 attach 缓冲是协议错误。
pub fn xdg_ack(c: &mut Conn, xs: u32, serial: u32) -> io::Result<()> {
    c.send(xs, 4, Msg::new().u32(serial))
}

// --- xdg_toplevel
// request 0: destroy
pub fn toplevel_destroy(c: &mut Conn, tl: u32) -> io::Result<()> {
    c.send(tl, 0, &Msg::new())
}

// request 2: set_title(string)
pub fn toplevel_set_title(c: &mut Conn, tl: u32, title: &str) -> io::Result<()> {
    c.send(tl, 2, Msg::new().string(title))
}

// request 3: set_app_id(string)。决定任务栏图标与「按应用分输入法」的匹配名。
pub fn toplevel_set_app_id(c: &mut Conn, tl: u32, app_id: &str) -> io::Result<()> {
    c.send(tl, 3, Msg::new().string(app_id))
}

// request 8: set_min_size(width int, height int)
pub fn toplevel_set_min_size(c: &mut Conn, tl: u32, w: i32, h: i32) -> io::Result<()> {
    c.send(tl, 8, Msg::new().i32(w).i32(h))
}

// --- wl_seat
// request 0: get_pointer(id new_id)
pub fn seat_get_pointer(c: &mut Conn, seat: u32, id: u32) -> io::Result<()> {
    c.send(seat, 0, Msg::new().new_id(id))
}

// request 1: get_keyboard(id new_id)
pub fn seat_get_keyboard(c: &mut Conn, seat: u32, id: u32) -> io::Result<()> {
    c.send(seat, 1, Msg::new().new_id(id))
}

// ---------------------------------------------------------------------------
// zxdg-decoration-unstable-v1：向合成器要「服务端装饰」，也就是系统标题栏
// ---------------------------------------------------------------------------
//
// 不声明这个协议，KWin 会按「客户端自己画装饰」处理：既不给标题栏，也不给
// 关闭按钮，窗口还不能拖动——自绘窗口里最容易被忽略的坑。
// 声明后由合成器画原生标题栏（Breeze / Adwaita 都是它自己的样式），
// 点 ✕ 会以 xdg_toplevel.close 发回来。

// zxdg_decoration_manager_v1 request 1: get_toplevel_decoration(new_id, toplevel)
pub fn decoration_get_toplevel(c: &mut Conn, mgr: u32, id: u32, toplevel: u32) -> io::Result<()> {
    c.send(mgr, 1, Msg::new().new_id(id).u32(toplevel))
}

// zxdg_toplevel_decoration_v1 request 1: set_mode(mode uint)
// 取值是 1 = client_side、2 = server_side（这个枚举从 1 开始，
// 和 xdg_toplevel 里那些从 0 开始的枚举不一样，写反了会表现为「谁都不画标题栏」）
pub fn decoration_set_mode(c: &mut Conn, deco: u32, mode: u32) -> io::Result<()> {
    c.send(deco, 1, Msg::new().u32(mode))
}

// --- wl_pointer
// request 0: set_cursor(serial uint, surface object, hotspot_x int, hotspot_y int)
// 传 0 表示隐藏光标（由合成器决定画什么）。
// 实际走的是 wp_cursor_shape_manager_v1（能跟随桌面光标主题），
// 这个留作「没有 cursor-shape 协议」时的兜底。
#[allow(dead_code)]
pub fn pointer_set_cursor(
    c: &mut Conn,
    ptr: u32,
    serial: u32,
    surface: u32,
    hx: i32,
    hy: i32,
) -> io::Result<()> {
    c.send(ptr, 0, Msg::new().u32(serial).u32(surface).i32(hx).i32(hy))
}

// --- wp_cursor_shape_manager_v1
// request 1: get_pointer(cursor_shape_device new_id, pointer object)
pub fn cursor_shape_get_pointer(c: &mut Conn, mgr: u32, id: u32, pointer: u32) -> io::Result<()> {
    c.send(mgr, 1, Msg::new().new_id(id).u32(pointer))
}

// request 1: set_shape(serial uint, shape uint)。1 = default，即系统箭头。
// 用这个协议而不是自建光标表面：不用读光标主题、不用画，且各桌面都会跟着
// 自己的光标尺寸与缩放走。
//
// 注意 opcode 是 1，不是 0：wp_cursor_shape_device_v1 的 request 0 是
// destroy。写成 0 的后果极其隐蔽——合成器按 destroy 处理（无参数），多出来的
// 8 字节被当成下一条消息的头部，整个字节流从此错位；过一会儿才报一句
// `invalid object N`（N 正是这个已被销毁的光标设备），看起来跟光标毫无关系。
pub fn cursor_shape_set(c: &mut Conn, dev: u32, serial: u32, shape: u32) -> io::Result<()> {
    c.send(dev, 1, Msg::new().u32(serial).u32(shape))
}
