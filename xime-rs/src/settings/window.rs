//! 设置窗口的窗口外壳：Wayland 下的 `xdg_toplevel`。
//!
//! # 为什么自己开窗口
//!
//! Slint 的 `backend-winit` 会拖进 calloop 与 xkbcommon 的 dlopen 依赖，
//! 而项目的目标是 musl 静态链接、零动态依赖。既然候选窗已经手写了一份
//! Wayland 客户端（`wire.rs` / `proto.rs` / `shm.rs` / `layer_popup.rs`），
//! 设置页的普通窗口顺着同一条路走，只多几十个协议请求。
//!
//! 与候选窗的区别在协议选择：候选窗用 `zwlr_layer_shell_v1`（要贴光标、
//! 不能抢焦点），设置页是**普通应用窗口**——要有标题栏、能被平铺、能被
//! Alt+Tab 选中，这些只有 `xdg_toplevel` 给。
//!
//! # configure / ack 握手
//!
//! 顺序不能错：先 commit 一个不带 buffer 的 surface → 合成器回
//! `xdg_surface.configure(serial)` 与 `xdg_toplevel.configure(w,h)` →
//! 先 `ack_configure(serial)` 再 attach buffer 并 commit。少一步 ack 就
//! attach，合成器会直接断开连接。
//!
//! # 输入
//!
//! `wl_pointer` / `wl_keyboard` 的事件翻成 Slint 的 `WindowEvent`。
//! 键盘走 evdev 键码，这里的映射只覆盖设置页用得到的字符（字母、数字、
//! 常见符号、退格、Esc）——设置页不承担正文输入，不需要完整的键盘布局。

use std::cell::RefCell;
use std::rc::Rc;

use slint::platform::software_renderer::{MinimalSoftwareWindow, PremultipliedRgbaColor};
use slint::platform::{Key, PointerEventButton, WindowAdapter, WindowEvent};
use slint::{ComponentHandle, LogicalPosition, Model, PhysicalSize};

use crate::proto;
use crate::wire::{Conn, DISPLAY_ID};

use super::view::Controller;
use super::view_slint::{
    exec, install_platform, push_model, push_tokens, wire_callbacks, Cmd, PickerState,
    SettingsWindow,
};

const TITLE: &str = "xime 设置";
/// 与 fcitx5 的 program 字段对得上，便于「按应用分默认输入法」在设置页
/// 自己也生效。命不中任何 `[apps]` 规则时就是跟随全局，没有副作用。
const APP_ID: &str = "xime-settings";
const START_W: i32 = 720;
const START_H: i32 = 620;
/// zxdg-decoration 的 mode 枚举：1 = 客户端装饰，2 = 服务端装饰。
/// 枚举从 1 开始，不是 0——这一点和 xdg_toplevel 的枚举不同。
const DECO_SERVER_SIDE: u32 = 2;
const DECO_CLIENT_SIDE: u32 = 1;
const MIN_W: i32 = 560;
const MIN_H: i32 = 420;

pub fn run(ctl: &mut dyn Controller) -> Result<(), String> {
    if std::env::var_os("WAYLAND_DISPLAY").is_none() {
        return Err(
            "当前不是 Wayland 会话（X11 下的窗口后端还没做）。可以先用 `xime --settings --print` 查看与修改设置"
                .into(),
        );
    }

    let mut win = Win::new()?;

    let window = install_platform();
    window.set_size(PhysicalSize::new(START_W as u32, START_H as u32));
    let ui = SettingsWindow::new().map_err(|e| format!("创建设置界面失败：{e}"))?;
    push_tokens(&ui, ctl.tokens());
    push_model(&ui, ctl.model());
    wire_callbacks(&ui, win.cmds.clone());
    ui.show().map_err(|e| format!("显示窗口失败：{e}"))?;
    window.request_redraw();

    win.main_loop(ctl, &ui, &window)
}

struct Win {
    conn: Conn,
    reg: u32,
    comp: u32,
    shm_global: u32,
    wm: u32,
    seat: u32,
    cursor_mgr: u32,
    /// zxdg_decoration_manager_v1，没有的话（部分平铺合成器）就自己画
    deco_mgr: u32,
    /// zxdg_toplevel_decoration_v1
    deco: u32,
    ptr: u32,
    kbd: u32,
    cursor_dev: u32,
    surf: u32,
    xs: u32,
    tl: u32,
    buf: Option<xime_wl::ShmBuffer>,
    /// 合成器给的 serial，等着和下一帧的 commit 一起 ack
    pending_ack: Option<u32>,
    /// 逻辑尺寸（合成器 configure 的 w/h）
    size: (i32, i32),
    scale: f32,
    hover: (f32, f32),
    shift: bool,
    ctrl: bool,
    /// 最近一次指针按键的 serial。`xdg_toplevel.move` 要拿它当「哪一次按下」
    /// 的凭据，合成器据此把这次拖动接管过去。
    press_serial: u32,
    /// 界面回调把操作塞进这里，主循环取出来交给 `Controller`
    cmds: Rc<RefCell<Vec<Cmd>>>,
    /// 有未保存改动时，第一次「关闭」只提示不关，第二次才真的关。
    /// 合成器的关闭请求（标题栏 ✕）没法弹出「是否保存」对话框——窗口是
    /// 自绘的，做对话框得自己画一层模态。用底栏横幅 + 二次确认代替：
    /// 数据不会丢，也不会为了一个提示引入整套模态基础设施。
    close_armed: bool,
    dead: bool,
    /// `XIME_SETTINGS_DIAG` 下「未处理事件」还剩多少条可打。
    /// 启动阶段 wl_shm.format 之类的闲聊会刷十几行，用完就闭嘴。
    diag_budget: i32,
}

impl Win {
    fn new() -> Result<Win, String> {
        let conn = Conn::connect_client().map_err(|e| format!("连不上 Wayland：{e}"))?;
        let mut w = Win {
            conn,
            reg: 0,
            comp: 0,
            shm_global: 0,
            wm: 0,
            seat: 0,
            cursor_mgr: 0,
            deco_mgr: 0,
            deco: 0,
            ptr: 0,
            kbd: 0,
            cursor_dev: 0,
            surf: 0,
            xs: 0,
            tl: 0,
            buf: None,
            pending_ack: None,
            size: (START_W, START_H),
            scale: 1.0,
            hover: (0.0, 0.0),
            shift: false,
            ctrl: false,
            press_serial: 0,
            cmds: Rc::new(RefCell::new(Vec::new())),
            close_armed: false,
            dead: false,
            diag_budget: 40,
        };
        w.scan()?;
        if w.comp == 0 {
            return Err("合成器没有 wl_compositor".into());
        }
        if w.shm_global == 0 {
            return Err("合成器没有 wl_shm".into());
        }
        if w.wm == 0 {
            return Err("合成器没有 xdg_wm_base，这不像一个标准 Wayland 桌面".into());
        }
        w.create_window()?;
        Ok(w)
    }

    /// 扫注册表，绑我们需要的几个全局。
    fn scan(&mut self) -> Result<(), String> {
        self.reg = self.conn.alloc_id();
        proto::get_registry(&mut self.conn, self.reg).map_err(|e| e.to_string())?;
        let cb = self.conn.alloc_id();
        proto::sync(&mut self.conn, cb).map_err(|e| e.to_string())?;
        loop {
            self.conn.wait(-1).map_err(|e| e.to_string())?;
            self.conn.fill().map_err(|e| e.to_string())?;
            while let Some(m) = self.conn.next_msg() {
                if m.obj == self.reg && m.opcode == 0 {
                    self.on_global(m)?;
                } else if m.obj == cb && m.opcode == 0 {
                    return Ok(());
                } else if m.obj == DISPLAY_ID && m.opcode == 0 {
                    return Err("扫描注册表时合成器报了协议错误".into());
                }
            }
        }
    }

    fn on_global(&mut self, mut m: crate::wire::Incoming) -> Result<(), String> {
        let name = m.args.u32();
        let iface = m.args.string().unwrap_or_default();
        let version = m.args.u32();
        if diag() {
            eprintln!("[diag] global {iface} v{version}");
        }
        let e = |e: std::io::Error| e.to_string();
        match iface.as_str() {
            proto::IFACE_COMPOSITOR => {
                self.comp = self.conn.alloc_id();
                proto::bind(
                    &mut self.conn,
                    self.reg,
                    name,
                    &iface,
                    version.min(4),
                    self.comp,
                )
                .map_err(e)?;
            }
            proto::IFACE_SHM => {
                self.shm_global = self.conn.alloc_id();
                proto::bind(&mut self.conn, self.reg, name, &iface, 1, self.shm_global)
                    .map_err(e)?;
            }
            proto::IFACE_XDG_WM_BASE => {
                self.wm = self.conn.alloc_id();
                proto::bind(
                    &mut self.conn,
                    self.reg,
                    name,
                    &iface,
                    version.min(6),
                    self.wm,
                )
                .map_err(e)?;
            }
            proto::IFACE_SEAT => {
                self.seat = self.conn.alloc_id();
                // v5 起才有 repeat_info；取 7 是各家目前的稳定上限
                proto::bind(
                    &mut self.conn,
                    self.reg,
                    name,
                    &iface,
                    version.min(7),
                    self.seat,
                )
                .map_err(e)?;
            }
            proto::IFACE_DECORATION => {
                self.deco_mgr = self.conn.alloc_id();
                proto::bind(&mut self.conn, self.reg, name, &iface, 1, self.deco_mgr).map_err(e)?;
            }
            proto::IFACE_CURSOR_SHAPE => {
                self.cursor_mgr = self.conn.alloc_id();
                proto::bind(&mut self.conn, self.reg, name, &iface, 1, self.cursor_mgr)
                    .map_err(e)?;
            }
            _ => {}
        }
        Ok(())
    }

    fn create_window(&mut self) -> Result<(), String> {
        let e = |e: std::io::Error| e.to_string();
        self.surf = self.conn.alloc_id();
        proto::create_surface(&mut self.conn, self.comp, self.surf).map_err(e)?;
        self.xs = self.conn.alloc_id();
        proto::xdg_get_surface(&mut self.conn, self.wm, self.xs, self.surf).map_err(e)?;
        self.tl = self.conn.alloc_id();
        proto::xdg_get_toplevel(&mut self.conn, self.xs, self.tl).map_err(e)?;
        proto::toplevel_set_title(&mut self.conn, self.tl, TITLE).map_err(e)?;
        proto::toplevel_set_app_id(&mut self.conn, self.tl, APP_ID).map_err(e)?;
        proto::toplevel_set_min_size(&mut self.conn, self.tl, MIN_W, MIN_H).map_err(e)?;
        // 要原生标题栏。必须在第一次 commit 之前声明，合成器才会在 configure
        // 里带上装饰后的尺寸。没有这个 global（sway/Hyprland 不做服务端装饰）
        // 就跳过——那些桌面的窗口本来就没有标题栏，靠快捷键和边框。
        if self.deco_mgr != 0 {
            self.deco = self.conn.alloc_id();
            proto::decoration_get_toplevel(&mut self.conn, self.deco_mgr, self.deco, self.tl)
                .map_err(e)?;
            // 2 = server_side：优先要原生标题栏（Breeze / Adwaita 都是它自己
            // 的样式，比自绘更像本地应用）。合成器不接受就回 1，那时再切到自绘。
            //
            // XIME_DECORATION=client 可以强制自绘：排障用，也方便验证兜底
            // 路径（不依赖桌面本身有没有服务端装饰）。
            let mode = match std::env::var("XIME_DECORATION").as_deref() {
                Ok("client") => DECO_CLIENT_SIDE,
                _ => DECO_SERVER_SIDE,
            };
            proto::decoration_set_mode(&mut self.conn, self.deco, mode).map_err(e)?;
        }
        // 第一次提交不带 buffer：这是「请求 configure」的标准做法
        proto::surface_commit(&mut self.conn, self.surf).map_err(e)?;
        if diag() {
            // 报错里只有对象号（"invalid object 18"），没有名字。把号与名字的
            // 对应关系打出来，才可能从一行错误反查到是哪个对象出的问题。
            eprintln!(
                "[diag] ids comp={} shm={} wm={} seat={} deco={} \
                 surf={} xs={} tl={}",
                self.comp,
                self.shm_global,
                self.wm,
                self.seat,
                self.deco,
                self.surf,
                self.xs,
                self.tl
            );
        }
        Ok(())
    }

    fn main_loop(
        &mut self,
        ctl: &mut dyn Controller,
        ui: &SettingsWindow,
        window: &MinimalSoftwareWindow,
    ) -> Result<(), String> {
        let mut picker = PickerState::new();
        loop {
            let mut dirty = false;
            while let Some(m) = self.conn.next_msg() {
                dirty |= self.dispatch(m, ctl, ui, window)?;
                if self.dead {
                    return Ok(());
                }
            }

            // 界面回调 → Controller。放在这里而不是回调里，是因为回调运行在
            // Slint 的事件派发过程中，这时候改模型并重新下发会撞上它自己的
            // 借用检查（表现为 panic）。
            let pending: Vec<Cmd> = self.cmds.borrow_mut().drain(..).collect();
            if !pending.is_empty() {
                let mut close = false;
                let mut model_changed = false;
                for c in pending {
                    // 选择器命令只改 picker-* 顶层属性；返回 false 时绝不
                    // push_model，否则搜索框的文本与焦点会被重建掉。
                    if let Some(changed) = picker.handle(&c, ui, ctl) {
                        model_changed |= changed;
                        continue;
                    }
                    // 拖动是窗口自己的事：换成 Controller 的动作反而要给它
                    // 加一个它管不着的概念。
                    if matches!(c, Cmd::Drag) {
                        let e = |e: std::io::Error| e.to_string();
                        proto::toplevel_move(&mut self.conn, self.tl, self.seat, self.press_serial)
                            .map_err(e)?;
                        continue;
                    }
                    if !exec(c, ctl) {
                        close = true;
                    } else {
                        // 有新改动进来，撤销上一次「已确认关闭」，
                        // 否则按过 Esc 之后再改，再按 Esc 就直接丢了。
                        self.close_armed = false;
                        model_changed = true;
                    }
                }
                if model_changed {
                    push_model(ui, ctl.model());
                    picker.sync_configured(ui, ctl);
                }
                window.request_redraw();
                dirty = true;
                if close && self.try_close(ctl, ui, window) {
                    return Ok(());
                }
            }

            // ack 必须与「第一次带 buffer 的 commit」在同一次提交里，
            // 所以拖到这里统一做。
            if let Some(serial) = self.pending_ack.take() {
                let (lw, lh) = self.size;
                proto::xdg_ack(&mut self.conn, self.xs, serial).map_err(|e| e.to_string())?;
                // geometry 告诉合成器哪块是「窗口内容」；不设的话它按整个
                // 缓冲算，某些合成器会因此把窗口当成 0 尺寸。
                proto::xdg_set_geometry(&mut self.conn, self.xs, 0, 0, lw, lh)
                    .map_err(|e| e.to_string())?;
                dirty = true;
            }

            if dirty || window.has_active_animations() {
                self.draw(window)?;
            }

            // 有动画时用短超时把帧推起来，否则长等省电
            let timeout = if window.has_active_animations() {
                16
            } else {
                200
            };
            match self.conn.wait(timeout) {
                Ok(true) => self.conn.fill().map_err(|e| e.to_string())?,
                Ok(false) => {}
                Err(_) => return Ok(()),
            }
        }
    }

    /// 用户要求关窗。返回 true 表示真的关。
    ///
    /// 有未保存改动时先不关，只在底栏说一句；再要求一次才丢弃退出。
    /// 这样标题栏 ✕、底栏「取消」、Esc 三条路径行为一致。
    fn try_close(
        &mut self,
        ctl: &mut dyn Controller,
        ui: &SettingsWindow,
        window: &MinimalSoftwareWindow,
    ) -> bool {
        if !ctl.is_dirty() || self.close_armed {
            return true;
        }
        self.close_armed = true;
        ui.set_status_text("有未保存的改动：Ctrl+S 保存，或再按一次 Esc / ✕ 放弃并关闭".into());
        ui.set_status_ok(false);
        window.request_redraw();
        false
    }

    /// 处理一条事件。返回 true 表示需要重画。
    fn dispatch(
        &mut self,
        mut m: crate::wire::Incoming,
        ctl: &mut dyn Controller,
        ui: &SettingsWindow,
        window: &MinimalSoftwareWindow,
    ) -> Result<bool, String> {
        let slint_win = ui.window();
        let e = |e: std::io::Error| e.to_string();

        // 合成器/协议错误
        if m.obj == DISPLAY_ID && m.opcode == 0 {
            let _obj = m.args.u32();
            let code = m.args.u32();
            let msg = m.args.string().unwrap_or_default();
            return Err(format!("Wayland 协议错误 code={code}: {msg}"));
        }
        // xdg_wm_base.ping
        if m.obj == self.wm && m.opcode == 0 {
            let serial = m.args.u32();
            proto::xdg_pong(&mut self.conn, self.wm, serial).map_err(e)?;
            return Ok(false);
        }
        // xdg_surface.configure
        if m.obj == self.xs && m.opcode == 0 {
            let serial = m.args.u32();
            self.pending_ack = Some(serial);
            return Ok(true);
        }
        // xdg_toplevel.configure
        if m.obj == self.tl && m.opcode == 0 {
            let w = m.args.i32();
            let h = m.args.i32();
            if diag() {
                eprintln!(
                    "[diag] toplevel.configure {w}x{h} (当前 {}x{})",
                    self.size.0, self.size.1
                );
            }
            // 0 表示「你自己定」，沿用当前尺寸即可
            if w > 0 && h > 0 && (w, h) != self.size {
                self.size = (w, h);
                return Ok(true);
            }
            return Ok(false);
        }
        // zxdg_toplevel_decoration_v1.configure(mode)：1 = 合成器画标题栏，
        // 2 = 客户端自己画。按它切换，避免双标题栏；也避免「谁都不画」。
        if self.deco != 0 && m.obj == self.deco && m.opcode == 0 {
            let mode = m.args.u32();
            ui.set_custom_titlebar(mode != DECO_SERVER_SIDE);
            return Ok(true);
        }
        // xdg_toplevel.close：用户点了标题栏的关闭
        if m.obj == self.tl && m.opcode == 1 {
            if self.try_close(ctl, ui, window) {
                self.dead = true;
            }
            return Ok(true);
        }
        // wl_seat.capabilities
        if m.obj == self.seat && m.opcode == 0 {
            let caps = m.args.u32();
            if diag() {
                eprintln!(
                    "[diag] seat.capabilities caps={caps} ptr={} kbd={}",
                    self.ptr, self.kbd
                );
            }
            if caps & 1 != 0 && self.ptr == 0 {
                self.ptr = self.conn.alloc_id();
                let p = self.ptr;
                proto::seat_get_pointer(&mut self.conn, self.seat, p).map_err(e)?;
            }
            if caps & 2 != 0 && self.kbd == 0 {
                self.kbd = self.conn.alloc_id();
                let k = self.kbd;
                proto::seat_get_keyboard(&mut self.conn, self.seat, k).map_err(e)?;
            }
            return Ok(false);
        }

        // wl_buffer.release：合成器用完这一帧了。看到它就说明 buffer 真的
        // 被消费过——这是判断「窗口有没有上屏」的可靠信号。
        if let Some(b) = &self.buf {
            if m.obj == b.buffer && m.opcode == 0 {
                return Ok(false);
            }
        }
        if self.ptr != 0 && m.obj == self.ptr {
            return self.on_pointer(m, ui, window).map(|_| true);
        }
        if self.kbd != 0 && m.obj == self.kbd {
            return self.on_keyboard(m, ctl, ui, window);
        }
        let _ = &slint_win;
        if diag() && self.diag_budget > 0 {
            self.diag_budget -= 1;
            eprintln!("[diag] 未处理事件 obj={} op={}", m.obj, m.opcode);
        }
        Ok(false)
    }

    fn on_pointer(
        &mut self,
        mut m: crate::wire::Incoming,
        ui: &SettingsWindow,
        _window: &MinimalSoftwareWindow,
    ) -> Result<(), String> {
        let e = |e: std::io::Error| e.to_string();
        let win = ui.window();
        match m.opcode {
            // enter(serial, surface, sx, sy)：sx/sy 是 24.8 定点
            0 => {
                let serial = m.args.u32();
                let _surface = m.args.u32();
                let sx = fixed(m.args.i32());
                let sy = fixed(m.args.i32());
                self.hover = (sx, sy);
                if diag() {
                    eprintln!("[diag] pointer.enter {sx:.1},{sy:.1}");
                }
                // 用一个很小的表面 + 光标形状协议，让合成器画系统箭头：
                // 比自己建 cursor surface 省事，也会跟着桌面的光标主题走。
                if self.cursor_mgr != 0 && self.kbd == 0 || self.cursor_mgr != 0 {
                    if self.cursor_dev == 0 {
                        self.cursor_dev = self.conn.alloc_id();
                        let d = self.cursor_dev;
                        let p = self.ptr;
                        proto::cursor_shape_get_pointer(&mut self.conn, self.cursor_mgr, d, p)
                            .map_err(e)?;
                    }
                    proto::cursor_shape_set(&mut self.conn, self.cursor_dev, serial, 1)
                        .map_err(e)?;
                }
                win.dispatch_event(WindowEvent::PointerMoved {
                    position: LogicalPosition::new(sx, sy),
                });
            }
            1 => {
                win.dispatch_event(WindowEvent::PointerExited);
            }
            // motion(time, sx, sy)
            2 => {
                let _t = m.args.u32();
                let sx = fixed(m.args.i32());
                let sy = fixed(m.args.i32());
                self.hover = (sx, sy);
                if diag() {
                    eprintln!("[diag] pointer.motion {sx:.1},{sy:.1}");
                }
                win.dispatch_event(WindowEvent::PointerMoved {
                    position: LogicalPosition::new(sx, sy),
                });
            }
            // button(serial, time, button, state)
            3 => {
                let serial = m.args.u32();
                let _t = m.args.u32();
                let btn = m.args.u32();
                let state = m.args.u32();
                let button = match btn {
                    0x110 => PointerEventButton::Left,
                    0x111 => PointerEventButton::Right,
                    0x112 => PointerEventButton::Middle,
                    _ => PointerEventButton::Other,
                };
                let pos = LogicalPosition::new(self.hover.0, self.hover.1);
                if diag() {
                    eprintln!(
                        "[diag] pointer.button btn=0x{btn:x} state={state} at {:.1},{:.1}",
                        self.hover.0, self.hover.1
                    );
                }
                if state == 1 {
                    self.press_serial = serial;
                    win.dispatch_event(WindowEvent::PointerPressed {
                        position: pos,
                        button,
                    });
                } else {
                    win.dispatch_event(WindowEvent::PointerReleased {
                        position: pos,
                        button,
                    });
                }
            }
            // axis(time, axis, value)：value 是 24.8 定点，一「格」约 15
            4 => {
                let _t = m.args.u32();
                let axis = m.args.u32();
                let v = fixed(m.args.i32()) * 40.0;
                let (dx, dy) = if axis == 0 { (0.0, v) } else { (v, 0.0) };
                win.dispatch_event(WindowEvent::PointerScrolled {
                    position: LogicalPosition::new(self.hover.0, self.hover.1),
                    delta_x: dx,
                    delta_y: dy,
                });
            }
            _ => {}
        }
        Ok(())
    }

    fn on_keyboard(
        &mut self,
        mut m: crate::wire::Incoming,
        ctl: &mut dyn Controller,
        ui: &SettingsWindow,
        window: &MinimalSoftwareWindow,
    ) -> Result<bool, String> {
        let win = ui.window();
        match m.opcode {
            // modifiers(serial, depressed, latched, locked, group)
            4 => {
                let _s = m.args.u32();
                let dep = m.args.u32();
                self.shift = dep & 1 != 0;
                self.ctrl = dep & 4 != 0;
            }
            // key(serial, time, key, state)
            3 => {
                let _s = m.args.u32();
                let _t = m.args.u32();
                let key = m.args.u32();
                let state = m.args.u32();
                if state == 1 {
                    // Ctrl+S 保存。界面里没绑这个组合，所以在协议层拦。
                    if self.ctrl && key == 31 {
                        if ui.get_picker_open() {
                            self.cmds.borrow_mut().push(Cmd::PickerClose);
                        }
                        let _ = ctl.save();
                        push_model(ui, ctl.model());
                        return Ok(true);
                    }
                    // Ctrl+1/2/3/4 切页：纯键盘操作与 ydotool 验收用。
                    if self.ctrl && matches!(key, 2..=5) {
                        if ui.get_picker_open() {
                            self.cmds.borrow_mut().push(Cmd::PickerClose);
                        }
                        let page = (key - 2) as i32;
                        if (page as usize) < ui.get_groups().row_count() {
                            ui.set_current(page);
                        }
                        return Ok(true);
                    }
                    // Esc：选择器打开时只关列表，绝不关设置窗。
                    if key == 1 {
                        if ui.get_picker_open() {
                            self.cmds.borrow_mut().push(Cmd::PickerClose);
                            return Ok(true);
                        }
                        if self.try_close(ctl, ui, window) {
                            self.dead = true;
                        }
                        return Ok(true);
                    }

                    // 按应用页：字符直接进选择器搜索框。不依赖 Slint 的
                    // TextInput 焦点——本机没有可靠的指针注入，键盘是唯一
                    // 可自动验收的通道。
                    if ui.get_current() == 1 && !self.ctrl {
                        let open = ui.get_picker_open();
                        if open {
                            match key {
                                108 => {
                                    self.cmds.borrow_mut().push(Cmd::PickerMove(1));
                                    return Ok(true);
                                }
                                103 => {
                                    self.cmds.borrow_mut().push(Cmd::PickerMove(-1));
                                    return Ok(true);
                                }
                                28 => {
                                    self.cmds.borrow_mut().push(Cmd::PickerConfirm);
                                    return Ok(true);
                                }
                                14 => {
                                    let mut q = ui.get_picker_query().to_string();
                                    q.pop();
                                    self.cmds.borrow_mut().push(Cmd::PickerQuery(q));
                                    return Ok(true);
                                }
                                _ => {}
                            }
                        } else if key == 108 {
                            // 关闭状态下按 ↓ 展开候选列表。
                            self.cmds.borrow_mut().push(Cmd::PickerToggle);
                            return Ok(true);
                        }

                        if let Some(c) = key_to_text(key, self.shift) {
                            if !c.is_control() {
                                let mut q = ui.get_picker_query().to_string();
                                q.push(c);
                                self.cmds.borrow_mut().push(Cmd::PickerQuery(q));
                                return Ok(true);
                            }
                        }
                    }

                    // 交给 Slint。它会把字符喂给获得焦点的 TextInput，
                    // 方向键/编辑键则交给 FocusScope 处理。
                    if let Some(text) = key_to_slint_text(key, self.shift) {
                        win.dispatch_event(WindowEvent::KeyPressed { text });
                    }
                } else if let Some(text) = key_to_slint_text(key, self.shift) {
                    win.dispatch_event(WindowEvent::KeyReleased { text });
                }
            }
            _ => {}
        }
        Ok(true)
    }

    fn draw(&mut self, window: &MinimalSoftwareWindow) -> Result<(), String> {
        if self.surf == 0 {
            return Ok(());
        }
        let (lw, lh) = self.size;
        if lw <= 0 || lh <= 0 {
            return Ok(());
        }
        let pw = (lw as f32 * self.scale).round() as i32;
        let ph = (lh as f32 * self.scale).round() as i32;
        // 尺寸必须与 Slint 的窗口一致，否则布局按错的宽度算
        if let Some(b) = &self.buf {
            if b.w != pw || b.h != ph {
                window.set_size(PhysicalSize::new(pw as u32, ph as u32));
                window.request_redraw();
            }
        } else {
            window.set_size(PhysicalSize::new(pw as u32, ph as u32));
        }
        let prev_buffer = self.buf.as_ref().map(|b| b.buffer);
        let scale = self.scale;
        {
            let b = xime_wl::ShmBuffer::ensure(
                &mut self.buf,
                &mut self.conn,
                self.shm_global,
                "xime-settings",
                pw,
                ph,
            )
            .map_err(|e| e.to_string())?;
            if diag() && prev_buffer != Some(b.buffer) {
                eprintln!(
                    "[diag] buffer 重建 {pw}x{ph} scale={} pool={} buffer={}",
                    scale, b.pool, b.buffer
                );
            }
        }

        let mut px = vec![PremultipliedRgbaColor::default(); (pw * ph) as usize];
        let mut rendered = false;
        window.draw_if_needed(|renderer| {
            renderer.render(&mut px, pw as usize);
            rendered = true;
        });
        if !rendered {
            return Ok(());
        }

        let e = |e: std::io::Error| e.to_string();
        // 必须重排字节序：PremultipliedRgbaColor 的内存顺序是 R,G,B,A，
        // 而 wl_shm 的 ARGB8888 在小端下是 B,G,R,A。直接把前者按字节流拷
        // 进去，红蓝会对调——Breeze 蓝 #3daee9 会显示成橙色 #e9ae3d，
        // 看上去特别像「主题读错了」，其实只是通道顺序。
        let pixels: Vec<u32> = px.iter().map(|p| crate::ui_slint::to_argb(*p)).collect();
        let buffer = {
            let b = self.buf.as_mut().expect("ShmBuffer::ensure 之后一定有");
            b.shm.upload(&pixels);
            b.buffer
        };
        proto::surface_attach(&mut self.conn, self.surf, Some(buffer), 0, 0).map_err(e)?;
        proto::surface_damage_buffer(&mut self.conn, self.surf, 0, 0, pw, ph).map_err(e)?;
        proto::surface_commit(&mut self.conn, self.surf).map_err(e)?;
        Ok(())
    }
}

impl Drop for Win {
    fn drop(&mut self) {
        if self.surf != 0 {
            let _ = proto::surface_destroy(&mut self.conn, self.surf);
        }
        if self.tl != 0 {
            let _ = proto::toplevel_destroy(&mut self.conn, self.tl);
        }
        let _ = self.conn.wait(0);
    }
}

/// 24.8 定点 → 逻辑像素。
fn fixed(v: i32) -> f32 {
    v as f32 / 256.0
}

/// 排障打印开关：`XIME_SETTINGS_DIAG=1` 时把窗口收到的事件打到 stderr。
///
/// 为什么要这个：设置页是手写的 Wayland 窗口，出问题时「窗口没画面 / 点了没反应」
/// 光看屏幕分不清是在合成器那一侧（没给 configure、没送指针）还是客户端这一侧
/// （收了不处理、算了错坐标）。日志把两侧的边界标出来，就能一句话定位。
fn diag() -> bool {
    std::env::var_os("XIME_SETTINGS_DIAG").is_some()
}

/// evdev 键码 → Slint 事件文本：普通字符走 `key_to_text`，编辑键/方向键
/// 走 Slint 的 `Key` 特殊码点（`Key::UpArrow.into()`）。
fn key_to_slint_text(key: u32, shift: bool) -> Option<slint::SharedString> {
    let special = match key {
        103 => Some(Key::UpArrow),
        108 => Some(Key::DownArrow),
        105 => Some(Key::LeftArrow),
        106 => Some(Key::RightArrow),
        102 => Some(Key::Home),
        107 => Some(Key::End),
        111 => Some(Key::Delete),
        _ => None,
    };
    if let Some(k) = special {
        return Some(k.into());
    }
    key_to_text(key, shift).map(|c| c.to_string().into())
}

/// evdev 键码 → 字符。
///
/// 只覆盖设置页要用的那部分：字母、数字、几个符号（`*` 尤其重要，
/// `code*` 这种尾通配要靠它）、空格、退格。不追求完整键盘布局——
/// 设置页不承担正文输入，中文输入本来也不该在设置页里打。
fn key_to_text(key: u32, shift: bool) -> Option<char> {
    let c = match key {
        // 字母：KEY_Q 起
        16 => pick(shift, 'q', 'Q'),
        17 => pick(shift, 'w', 'W'),
        18 => pick(shift, 'e', 'E'),
        19 => pick(shift, 'r', 'R'),
        20 => pick(shift, 't', 'T'),
        21 => pick(shift, 'y', 'Y'),
        22 => pick(shift, 'u', 'U'),
        23 => pick(shift, 'i', 'I'),
        24 => pick(shift, 'o', 'O'),
        25 => pick(shift, 'p', 'P'),
        30 => pick(shift, 'a', 'A'),
        31 => pick(shift, 's', 'S'),
        32 => pick(shift, 'd', 'D'),
        33 => pick(shift, 'f', 'F'),
        34 => pick(shift, 'g', 'G'),
        35 => pick(shift, 'h', 'H'),
        36 => pick(shift, 'j', 'J'),
        37 => pick(shift, 'k', 'K'),
        38 => pick(shift, 'l', 'L'),
        44 => pick(shift, 'z', 'Z'),
        45 => pick(shift, 'x', 'X'),
        46 => pick(shift, 'c', 'C'),
        47 => pick(shift, 'v', 'V'),
        48 => pick(shift, 'b', 'B'),
        49 => pick(shift, 'n', 'N'),
        50 => pick(shift, 'm', 'M'),
        // 数字行（KEY_1 = 2 … KEY_0 = 11）。shift 后只补 * 和 -，
        // 其余符号设置页用不到。
        2 => pick(shift, '1', '!'),
        3 => pick(shift, '2', '@'),
        4 => pick(shift, '3', '#'),
        5 => pick(shift, '4', '$'),
        6 => pick(shift, '5', '%'),
        7 => pick(shift, '6', '^'),
        8 => pick(shift, '7', '&'),
        9 => pick(shift, '8', '*'),
        10 => pick(shift, '9', '('),
        11 => pick(shift, '0', ')'),
        12 => pick(shift, '-', '_'),
        13 => pick(shift, '=', '+'),
        26 => pick(shift, '[', '{'),
        27 => pick(shift, ']', '}'),
        39 => pick(shift, ';', ':'),
        40 => pick(shift, '\'', '"'),
        41 => pick(shift, '`', '~'),
        43 => pick(shift, '\\', '|'),
        51 => pick(shift, ',', '<'),
        52 => pick(shift, '.', '>'),
        53 => pick(shift, '/', '?'),
        57 => ' ',
        // 退格：Slint 的 TextInput 认 U+0008
        14 => '\u{8}',
        // 回车与 Tab 给单行输入框够用
        28 => '\n',
        15 => '\t',
        _ => return None,
    };
    Some(c)
}

fn pick(shift: bool, lo: char, hi: char) -> char {
    if shift {
        hi
    } else {
        lo
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixed_point_converts() {
        assert_eq!(fixed(256), 1.0);
        assert_eq!(fixed(384), 1.5);
    }

    #[test]
    fn arrow_and_edit_keys_map_to_slint_special_keys() {
        let up: slint::SharedString = Key::UpArrow.into();
        let down: slint::SharedString = Key::DownArrow.into();
        let delete: slint::SharedString = Key::Delete.into();
        assert_eq!(key_to_slint_text(103, false), Some(up));
        assert_eq!(key_to_slint_text(108, false), Some(down));
        assert_eq!(key_to_slint_text(111, false), Some(delete));
        assert_eq!(key_to_slint_text(30, false), Some("a".into()));
        assert_eq!(key_to_slint_text(30, true), Some("A".into()));
    }

    #[test]
    fn letters_respect_shift() {
        assert_eq!(key_to_text(30, false), Some('a'));
        assert_eq!(key_to_text(30, true), Some('A'));
        // 31 = S，Ctrl+S 靠它
        assert_eq!(key_to_text(31, false), Some('s'));
    }

    #[test]
    fn star_is_reachable() {
        // code* 这种尾通配必须能打出来：shift + 8
        assert_eq!(key_to_text(9, true), Some('*'));
    }

    #[test]
    fn unknown_key_maps_to_none() {
        assert_eq!(key_to_text(255, false), None);
    }

    #[test]
    fn backspace_maps_to_control_char() {
        assert_eq!(key_to_text(14, false), Some('\u{8}'));
    }
}
