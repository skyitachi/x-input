//! layer-shell overlay 候选窗（fcitx5 DBus 前端在 Wayland 会话下专用）。
//!
//! 为什么需要它：DBus 前端服务的应用（微信、WPS、Electron）在 Wayland 桌面上是
//! XWayland 客户端，而 xime 自绘的候选窗是个 X11 override-redirect 窗口——它落在
//! 合成器的**窗口层**。启动器（Quickshell / rofi / fuzzel 一类）用的是全屏
//! `zwlr_layer_shell_v1` overlay 层，层级永远高于窗口层，所以候选窗被压在下面：
//! 轻则发灰，重则完全看不见。窗口规则救不了——override-redirect 不进 WM，
//! Wayland 也没有「置顶」这种请求。
//!
//! 唯一的办法是自己也进 overlay 层：另开一条普通 Wayland 连接，绑
//! `zwlr_layer_shell_v1`，layer=overlay，用 anchor top|left + margin 做绝对定位。
//! 同一层内按 surface 映射顺序叠放：启动器先映射、候选窗后映射，于是候选窗在上。
//!
//! 与 `x11_popup` 的关系：两者接口一致（`PopupSink`），由 `fcitx_dbus` 按可用性
//! 择优——Wayland 能用 layer-shell 就用它，否则退回 X11，再不行交回客户端自绘。
//!
//! 线程模型与 `x11_popup` 相同：连接与事件循环在独立线程，DBus 侧只发「显示/隐藏」。
//!
//! 键盘交互设为 none：候选窗不抢焦点，按键仍由应用经 DBus 送进来。输入区设空：
//! 鼠标事件穿透，不会挡住下面的应用。

use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use crate::config::{self, ConfigStore};
use crate::popup::{self, CandidateFrame, Mode, ShadowInsets, Style};
use crate::proto;
use crate::render::Canvas;
use crate::ui_slint::{shadow_window_pos, SharedSlint};
use crate::wire::{Conn, Incoming, DISPLAY_ID};

/// 候选条与光标行之间的垂直间距。
///
/// 原来是 2px，实际会「压住正在输入的那行字」：客户端上报的 `h` 往往只是字形
/// 高度（日志里见过 18、甚至 1），而中文字形带下伸部分、行框比它高，
/// 2px 的缝隙等于没有。给到 6px 才有肉眼可见的分隔。
const GAP: i32 = 6;

/// 光标矩形高度的下限。
///
/// 有的客户端（GTK/Chromium 那条路）上报 `h=1` 甚至 `0`，若直接拿来做
/// 「光标底边」，候选条会正好落在字行上。不足一行时按一行算。
const MIN_CURSOR_H: i32 = 16;
/// 与屏幕边缘至少留这么多
const EDGE: i32 = 8;
/// 命名空间：`hyprctl layers` / `swaymsg -t get_tree` 里能一眼认出是谁
const NAMESPACE: &str = "xime-popup";

pub struct Popup {
    tx: Sender<Cmd>,
}

enum Cmd {
    Show {
        /// 光标矩形（全局坐标）：x, y, w, h
        rect: (i32, i32, i32, i32),
        frame: CandidateFrame,
    },
    Hide,
}

impl Popup {
    /// 起一条 Wayland 连接并在独立线程里跑事件循环。
    ///
    /// 连不上、没有 `zwlr_layer_shell_v1`（GNOME/Mutter 就没有）、线程起不来都
    /// 返回 `None`——调用方据此退回 X11 或客户端自绘，不影响输入本身。
    pub fn spawn(config: Arc<ConfigStore>) -> Option<Popup> {
        let (tx, rx) = channel();
        let (ok_tx, ok_rx) = channel();
        let spawned = thread::Builder::new()
            .name("xime-layer-popup".into())
            .spawn(move || {
                // 线程级自愈：事件循环退出（连接被合成器断、wl_shm 分配失败…）
                // 之后重建连接继续服务。没有这一步时，进程还活着、输入法还在
                // 上屏，候选窗却从某一刻起再也不出现，而且一句日志都没有
                // ——「第一次输入有候选框，后面就没了」就是这么来的。
                // 重连时把同一个 ConfigStore 传进去，样式天然保持最新。
                let mut reported = false;
                let mut rebuild_fails = 0usize;
                loop {
                    match Win::new(config.clone()) {
                        Ok(mut win) => {
                            if !reported {
                                let _ = ok_tx.send(true);
                                reported = true;
                            }
                            rebuild_fails = 0;
                            if !win.run(&rx) {
                                // 发送端没了：调用方已经不要这个候选窗了
                                return;
                            }
                            eprintln!("xime-dbus: layer 候选窗事件循环已退出，重建连接后继续");
                        }
                        Err(e) => {
                            if !reported {
                                eprintln!("xime-dbus: layer-shell 候选窗不可用（{e}）");
                                let _ = ok_tx.send(false);
                                return;
                            }
                            rebuild_fails += 1;
                            if rebuild_fails > 5 {
                                eprintln!("xime-dbus: layer 候选窗重建连续失败 5 次（{e}），放弃");
                                return;
                            }
                            eprintln!("xime-dbus: layer 候选窗重建失败（{e}），稍后重试");
                        }
                    }
                    thread::sleep(Duration::from_millis(200));
                }
            });
        if spawned.is_err() {
            return None;
        }
        match ok_rx.recv_timeout(Duration::from_secs(3)) {
            Ok(true) => Some(Popup { tx }),
            _ => None,
        }
    }

    /// 离线探针（`--popup-layer-test`）用固定样式启动，不依赖磁盘配置。
    pub fn spawn_with_style(style: Style) -> Option<Popup> {
        let settings = config::Settings {
            layout: style.layout,
            cols: style.cols,
            theme: style.theme,
            ..Default::default()
        };
        Self::spawn(ConfigStore::from_settings(
            settings,
            config::CliOverrides::default(),
        ))
    }

    /// 显示一帧统一候选/提示帧。
    pub fn show_frame(&self, rect: (i32, i32, i32, i32), frame: &CandidateFrame) {
        let _ = self.tx.send(Cmd::Show {
            rect,
            frame: frame.clone(),
        });
    }

    /// 兼容旧探针/调用方的候选显示入口。
    #[allow(dead_code)]
    pub fn show(&self, rect: (i32, i32, i32, i32), cands: &[String], sel: usize, mode: Mode) {
        let frame = CandidateFrame {
            cands: cands.to_vec(),
            selected: sel,
            mode,
            ..CandidateFrame::default()
        };
        self.show_frame(rect, &frame);
    }

    pub fn hide(&self) {
        let _ = self.tx.send(Cmd::Hide);
    }
}

impl crate::session::PopupSink for Popup {
    fn show_frame(&self, rect: (i32, i32, i32, i32), frame: &CandidateFrame) {
        Popup::show_frame(self, rect, frame);
    }

    fn hide(&self) {
        Popup::hide(self);
    }

    fn backend(&self) -> &'static str {
        "layer"
    }
}

#[derive(Clone)]
struct Output {
    id: u32,
    /// 逻辑坐标（多显示器拼接后的原点）
    x: i32,
    y: i32,
    /// 逻辑尺寸
    w: i32,
    h: i32,
    scale: i32,
}

/// 一帧待提交的候选窗：位置 + 尺寸 + 像素
struct Frame {
    x: i32,
    y: i32,
    /// 逻辑尺寸（layer 层的表面尺寸）
    lw: i32,
    lh: i32,
    /// 物理尺寸（缓冲像素）
    pw: i32,
    ph: i32,
    scale: i32,
    pixels: Vec<u32>,
}

struct Win {
    conn: Conn,
    reg: u32,
    comp: u32,
    comp_ver: u32,
    shm_global: u32,
    shell: u32,
    outputs: Vec<Output>,
    /// 只取一个 output 名作为初始绑定；真正要用哪块屏由光标位置决定
    config: Arc<ConfigStore>,
    surf: u32,
    ls: u32,
    /// 当前 layer surface 挂在哪块屏上（outputs 下标）；换屏要重建
    on_output: Option<usize>,
    /// 合成器给的 configure serial，提交缓冲前必须 ack
    need_ack: Option<u32>,
    /// 是否已经收到过 configure 并 ack 过。没 ack 就 attach 缓冲，合成器会直接
    /// 断连接：「layerSurface was not configured, but a buffer was attached」
    configured: bool,
    /// 上一次交给合成器的表面尺寸。尺寸一变就必须重新走 configure，
    /// 所以这张「已配置」的凭证只对同一个尺寸有效。
    last_size: (i32, i32),
    /// 等 configure 期间暂存的这一帧
    pending: Option<Frame>,
    buf: Option<xime_wl::ShmBuffer>,
    mapped: bool,
    /// Slint 离屏渲染器；`XIME_POPUP_RENDER=canvas` 时置 None 走位图图集
    ui: Option<SharedSlint>,
    dead: bool,
}

impl Win {
    fn new(config: Arc<ConfigStore>) -> Result<Win, String> {
        let conn = Conn::connect_client().map_err(|e| format!("连不上 Wayland: {e}"))?;
        let style = config.style();
        let mut win = Win {
            conn,
            reg: 0,
            comp: 0,
            comp_ver: 0,
            shm_global: 0,
            shell: 0,
            outputs: Vec::new(),
            config,
            surf: 0,
            ls: 0,
            on_output: None,
            need_ack: None,
            configured: false,
            last_size: (0, 0),
            pending: None,
            buf: None,
            mapped: false,
            ui: None,
            dead: false,
        };
        win.scan()?;
        if win.comp == 0 {
            return Err("合成器没有 wl_compositor".into());
        }
        if win.shm_global == 0 {
            return Err("合成器没有 wl_shm".into());
        }
        if win.shell == 0 {
            return Err("合成器没有 zwlr_layer_shell_v1（GNOME 不支持，改用 X11 路径）".into());
        }

        // 渲染后端与 X11 路径保持一致：默认 Slint 软件渲染，Canvas 只作回退
        let backend = std::env::var("XIME_POPUP_RENDER")
            .ok()
            .map(|v| v.trim().to_ascii_lowercase());
        let force_canvas = matches!(backend.as_deref(), Some("canvas" | "legacy" | "atlas"));
        if !force_canvas {
            let scale = std::env::var("XIME_SCALE")
                .ok()
                .and_then(|s| s.parse::<f32>().ok())
                .filter(|v| v.is_finite() && *v > 0.0)
                .unwrap_or(1.0);
            match SharedSlint::get(scale, &style) {
                Some(u) => {
                    eprintln!("xime-dbus: 候选窗使用 Slint 软件渲染（scale={scale}）");
                    win.ui = Some(u);
                }
                None => eprintln!("xime-dbus: Slint 初始化失败，候选窗回退 Canvas 位图图集"),
            }
        }
        Ok(win)
    }

    /// 扫注册表：绑 compositor / shm / layer_shell，并记下每块屏的几何。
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
                    return Err("合成器在扫描注册表时报告了协议错误".into());
                }
                // 其余是 wl_output 的初始事件（geometry/mode/scale/done），在 on_global 里消费
            }
        }
    }

    fn on_global(&mut self, mut m: Incoming) -> Result<(), String> {
        let name = m.args.u32();
        let iface = m.args.string().unwrap_or_default();
        let version = m.args.u32();
        let e = |e: std::io::Error| e.to_string();
        match iface.as_str() {
            proto::IFACE_COMPOSITOR => {
                self.comp_ver = version.min(4);
                self.comp = self.conn.alloc_id();
                proto::bind(
                    &mut self.conn,
                    self.reg,
                    name,
                    &iface,
                    self.comp_ver,
                    self.comp,
                )
                .map_err(e)?;
            }
            proto::IFACE_SHM => {
                self.shm_global = self.conn.alloc_id();
                proto::bind(&mut self.conn, self.reg, name, &iface, 1, self.shm_global)
                    .map_err(e)?;
            }
            proto::IFACE_LAYER_SHELL => {
                self.shell = self.conn.alloc_id();
                // v2 起有 set_layer，v4 是 wlroots 目前的稳定上限；用不上更新版本的特性
                proto::bind(
                    &mut self.conn,
                    self.reg,
                    name,
                    &iface,
                    version.min(4),
                    self.shell,
                )
                .map_err(e)?;
            }
            proto::IFACE_OUTPUT => {
                // 位置换算需要 geometry(0) 与 mode(1)；scale(3) 用来决定渲染倍数
                let id = self.conn.alloc_id();
                proto::bind(&mut self.conn, self.reg, name, &iface, version.min(4), id)
                    .map_err(e)?;
                self.outputs.push(Output {
                    id,
                    x: 0,
                    y: 0,
                    w: 0,
                    h: 0,
                    scale: 1,
                });
            }
            _ => {}
        }
        Ok(())
    }

    /// 事件循环。返回 false 表示调用方已经关掉发送端，线程该收摊了。
    ///
    /// 任何时候退出都要说明原因：这个线程以前有两条静默 `return`，
    /// 「候选窗突然不再出现」查了整晚才定位到是它悄悄死了。
    fn run(&mut self, rx: &Receiver<Cmd>) -> bool {
        loop {
            while let Some(m) = self.conn.next_msg() {
                if self.dispatch(m).is_err() || self.dead {
                    eprintln!("xime-dbus: layer 候选窗事件循环退出（协议错误或连接已断）");
                    return true;
                }
            }
            match self.conn.wait(50) {
                Ok(true) => {
                    if let Err(e) = self.conn.fill() {
                        eprintln!("xime-dbus: layer 候选窗读连接失败（{e}），事件循环退出");
                        return true;
                    }
                    continue;
                }
                Ok(false) => {}
                Err(e) => {
                    eprintln!("xime-dbus: layer 候选窗等待事件失败（{e}），事件循环退出");
                    return true;
                }
            }
            match rx.recv_timeout(Duration::from_millis(1)) {
                Ok(Cmd::Show { rect, frame }) => {
                    if let Err(e) = self.show(rect, frame) {
                        eprintln!("xime-dbus: layer 候选窗显示失败: {e}");
                    }
                }
                Ok(Cmd::Hide) => {
                    if let Err(e) = self.hide() {
                        eprintln!("xime-dbus: layer 候选窗隐藏失败: {e}");
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return false,
            }
        }
    }

    fn dispatch(&mut self, mut m: Incoming) -> Result<(), String> {
        if m.obj == DISPLAY_ID && m.opcode == 0 {
            let _obj = m.args.u32();
            let code = m.args.u32();
            let msg = m.args.string().unwrap_or_default();
            eprintln!("xime-dbus: layer 候选窗协议错误 code={code}: {msg}");
            self.dead = true;
            return Ok(());
        }
        if self.reg != 0 && m.obj == self.reg {
            if m.opcode == 0 {
                return self.on_global(m);
            }
            if m.opcode == 1 {
                // global_remove：输出拔掉时对应 surface 由合成器发 closed
                return Ok(());
            }
            return Ok(());
        }
        // wl_output 事件：geometry=0, mode=1, done=2, scale=3
        if let Some(i) = self.outputs.iter().position(|o| o.id == m.obj) {
            match m.opcode {
                0 => {
                    let x = m.args.i32();
                    let y = m.args.i32();
                    let _pw = m.args.i32();
                    let _ph = m.args.i32();
                    self.outputs[i].x = x;
                    self.outputs[i].y = y;
                }
                1 => {
                    let _flags = m.args.u32();
                    let pw = m.args.i32();
                    let ph = m.args.i32();
                    let s = self.outputs[i].scale.max(1);
                    if pw > 0 && ph > 0 {
                        // mode 是物理像素，逻辑尺寸要除回 scale
                        self.outputs[i].w = (pw + s - 1) / s;
                        self.outputs[i].h = (ph + s - 1) / s;
                    }
                }
                3 => {
                    let f = m.args.i32();
                    if f > 0 {
                        self.outputs[i].scale = f;
                    }
                }
                _ => {}
            }
            return Ok(());
        }
        if self.ls != 0 && m.obj == self.ls {
            match m.opcode {
                0 => {
                    // configure(serial, width, height)：ack 之后才允许 attach 缓冲，
                    // 所以这里把等着的帧补交上去
                    let serial = m.args.u32();
                    self.need_ack = Some(serial);
                    self.configured = true;
                    if let Err(e) = self.flush() {
                        eprintln!("xime-dbus: layer 候选窗提交失败: {e}");
                        self.dead = true;
                    }
                }
                1 => {
                    // closed：合成器把这个 surface 收走了（换屏、重启合成器）。
                    // 标记重建，下次显示时重新走一遍创建流程。
                    eprintln!("xime-dbus: layer 候选窗被合成器关闭，下次显示时重建");
                    self.ls = 0;
                    self.surf = 0;
                    self.on_output = None;
                    self.mapped = false;
                    self.configured = false;
                    self.last_size = (0, 0);
                    self.pending = None;
                    let _ = xime_wl::ShmBuffer::destroy(&mut self.buf, &mut self.conn);
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn show(&mut self, rect: (i32, i32, i32, i32), frame: CandidateFrame) -> Result<(), String> {
        if frame.cands.is_empty() {
            return self.hide();
        }
        let out_idx = self.pick_output(rect);
        let out = self.outputs[out_idx].clone();
        let scale = self.render_scale(&out);
        let max_w = (out.w.max(1) - EDGE * 2) * scale;

        // 屏幕装不下就少显示几条：从尾部砍，但保证选中项一定在
        let mut shown = frame;
        let (mut pw, mut ph, mut pixels, mut insets) = self.render(&shown, scale);
        while shown.cands.len() > 1 && pw > max_w && shown.cands.len() > shown.selected + 1 {
            shown.cands.pop();
            let r = self.render(&shown, scale);
            pw = r.0;
            ph = r.1;
            pixels = r.2;
            insets = r.3;
        }
        if pw <= 0 || ph <= 0 {
            return self.hide();
        }
        let lw = ((pw + scale - 1) / scale).max(1);
        let lh = ((ph + scale - 1) / scale).max(1);
        if std::env::var_os("XIME_DIAG_UI").is_some() {
            eprintln!(
                "xime-dbus: [diag] layer show rect={rect:?} out={}x{}@{},{} scale={scale} px={pw}x{ph} logical={lw}x{lh} insets={insets:?}",
                out.w, out.h, out.x, out.y
            );
        }

        // 定位：光标矩形是全局坐标，换到这块屏的局部坐标再用 margin 摆
        let (cx, cy, _cw, ch) = rect;
        let ch = ch.max(MIN_CURSOR_H);
        let lx = cx - out.x;
        let ly = cy - out.y;
        let mut x = lx;
        let mut y = ly + ch + GAP;
        if y + lh > out.h - EDGE {
            y = ly - lh - GAP; // 光标贴着底部：翻到上方
        }
        // 阴影缓冲左上角多出 (left, top) 留白：窗口坐标向左上补偿让卡片本体贴齐
        let (wx, wy) = shadow_window_pos(x, y, insets);
        x = wx.clamp(0, (out.w - lw).max(0));
        y = wy.clamp(0, (out.h - lh).max(0));

        self.ensure_surface(out_idx, lw, lh)?;
        self.pending = Some(Frame {
            x,
            y,
            lw,
            lh,
            pw,
            ph,
            scale,
            pixels,
        });
        self.flush()
    }

    /// 把暂存的那一帧真正送上屏。
    ///
    /// 分两步是协议要求，不是多余动作：layer surface 在收到 configure 之前
    /// attach 缓冲会被合成器判成协议错误（Hyprland 直接断连接：
    /// `layerSurface was not configured, but a buffer was attached`）。
    /// 所以未 configure 时只提交尺寸，等 configure 事件回来再补缓冲。
    fn flush(&mut self) -> Result<(), String> {
        let Some(f) = self.pending.take() else {
            return Ok(());
        };
        // 尺寸变了：先只提交新尺寸（不碰缓冲，旧画面留在屏上不闪），
        // 等合成器回新的 configure 再挂新缓冲
        if self.last_size != (f.lw, f.lh) {
            proto::layer_set_size(&mut self.conn, self.ls, f.lw as u32, f.lh as u32)
                .map_err(|e| e.to_string())?;
            proto::surface_commit(&mut self.conn, self.surf).map_err(|e| e.to_string())?;
            self.last_size = (f.lw, f.lh);
            self.configured = false;
            self.pending = Some(f);
            return Ok(());
        }
        if !self.configured {
            // 还在等 configure：这一帧先压着，configure 回来时补交
            self.pending = Some(f);
            return Ok(());
        }
        if let Some(serial) = self.need_ack.take() {
            proto::layer_ack(&mut self.conn, self.ls, serial).map_err(|e| e.to_string())?;
        }
        {
            let b = xime_wl::ShmBuffer::ensure(
                &mut self.buf,
                &mut self.conn,
                self.shm_global,
                "xime-layer-popup",
                f.pw,
                f.ph,
            )
            .map_err(|e| e.to_string())?;
            b.shm.upload(&f.pixels);
        }
        proto::layer_set_size(&mut self.conn, self.ls, f.lw as u32, f.lh as u32)
            .map_err(|e| e.to_string())?;
        proto::layer_set_margin(&mut self.conn, self.ls, f.y, 0, 0, f.x)
            .map_err(|e| e.to_string())?;
        proto::surface_set_buffer_scale(&mut self.conn, self.surf, f.scale)
            .map_err(|e| e.to_string())?;
        if let Some(b) = &self.buf {
            proto::surface_attach(&mut self.conn, self.surf, Some(b.buffer), 0, 0)
                .map_err(|e| e.to_string())?;
        }
        proto::surface_damage(&mut self.conn, self.surf, 0, 0, f.lw, f.lh)
            .map_err(|e| e.to_string())?;
        proto::surface_commit(&mut self.conn, self.surf).map_err(|e| e.to_string())?;
        self.mapped = true;
        if std::env::var_os("XIME_DIAG_UI").is_some() {
            eprintln!(
                "xime-dbus: [diag] layer flush attach {}x{} at {},{}",
                f.lw, f.lh, f.x, f.y
            );
        }
        Ok(())
    }

    fn hide(&mut self) -> Result<(), String> {
        if !self.mapped {
            return Ok(());
        }
        if let Some(serial) = self.need_ack.take() {
            proto::layer_ack(&mut self.conn, self.ls, serial).map_err(|e| e.to_string())?;
        }
        proto::surface_attach(&mut self.conn, self.surf, None, 0, 0).map_err(|e| e.to_string())?;
        proto::surface_commit(&mut self.conn, self.surf).map_err(|e| e.to_string())?;
        self.mapped = false;
        // 隐藏后直接把这个 layer surface 拆掉，下次显示重建。
        //
        // 不能复用：surface 撤回缓冲就等于 unmap，KWin 之后不会再为
        // `set_size` 回 configure，而复用的 surface 恰好要等那次 configure
        // 才肯挂缓冲 —— 于是第二次输入起候选窗永远不出现，且没有任何报错。
        // 新建 surface 的首次提交必定回 configure，是最省心的路径；
        // 共用一条连接、共用 wl_shm 缓冲池，开销只有一对对象的新建/销毁。
        let _ = proto::layer_destroy(&mut self.conn, self.ls);
        let _ = proto::surface_destroy(&mut self.conn, self.surf);
        self.ls = 0;
        self.surf = 0;
        self.on_output = None;
        self.configured = false;
        self.last_size = (0, 0);
        self.pending = None;
        Ok(())
    }

    /// 光标落在哪块屏上；落在拼接缝或屏幕外时取距离最近的那块。
    fn pick_output(&self, rect: (i32, i32, i32, i32)) -> usize {
        if self.outputs.is_empty() {
            return 0;
        }
        let (cx, cy) = (rect.0, rect.1 + rect.3 / 2);
        let inside = self
            .outputs
            .iter()
            .position(|o| o.w > 0 && cx >= o.x && cx < o.x + o.w && cy >= o.y && cy < o.y + o.h);
        inside.unwrap_or_else(|| {
            self.outputs
                .iter()
                .enumerate()
                .min_by_key(|(_, o)| {
                    let dx = (cx - (o.x + o.w / 2)).abs() as i64;
                    let dy = (cy - (o.y + o.h / 2)).abs() as i64;
                    dx * dx + dy * dy
                })
                .map(|(i, _)| i)
                .unwrap_or(0)
        })
    }

    /// 渲染倍数：优先 XIME_SCALE 锁定，其次光标的整数 scale。
    fn render_scale(&self, out: &Output) -> i32 {
        if let Ok(v) = std::env::var("XIME_SCALE") {
            if let Ok(f) = v.trim().parse::<f32>() {
                if f.is_finite() && f > 0.0 {
                    return f.round().max(1.0) as i32;
                }
            }
        }
        out.scale.max(1)
    }

    /// 画一帧，返回（物理宽、物理高、ARGB8888 像素、阴影逻辑留白）
    fn render(&mut self, frame: &CandidateFrame, scale: i32) -> (i32, i32, Vec<u32>, ShadowInsets) {
        self.config.maybe_reload();
        let style = self.config.style();
        if let Some(ui) = self.ui.as_ref() {
            // 切换提示走 .slint 的 osd 分支：单标签、无序号。
            // scale 随请求携带，换屏后由共享渲染线程自行切换，不需要重建渲染器。
            let rendered = if frame.mode == Mode::Osd {
                ui.render_osd(
                    frame.cands.first().map(String::as_str).unwrap_or(""),
                    scale as f32,
                    &style,
                )
            } else {
                ui.render_frame(frame, scale as f32, &style)
            };
            if let Some(r) = rendered {
                return r;
            }
        }
        // --legacy-ui、Slint 初始化失败或渲染线程退出：退回手写 Canvas
        let probe = Canvas::new(1, 1);
        let text = frame.cands.first().map(String::as_str).unwrap_or("");
        let (w, h) = if frame.mode == Mode::Osd {
            popup::measure_osd(&probe, text, &style)
        } else {
            popup::measure(&probe, &frame.cands, &style)
        };
        if w <= 0 || h <= 0 {
            return (0, 0, Vec::new(), ShadowInsets::ZERO);
        }
        let mut c = Canvas::new(w, h);
        popup::paint(&mut c, &frame.cands, &style, frame.mode);
        (w, h, c.px, ShadowInsets::ZERO)
    }

    fn ensure_surface(&mut self, out_idx: usize, lw: i32, lh: i32) -> Result<(), String> {
        if self.ls != 0 && self.on_output == Some(out_idx) {
            return Ok(());
        }
        if self.ls != 0 {
            // 换屏：先把旧的拆掉，同一条连接上不能有两个 layer surface 占同一块屏
            let _ = proto::layer_destroy(&mut self.conn, self.ls);
            let _ = proto::surface_destroy(&mut self.conn, self.surf);
            self.ls = 0;
            self.surf = 0;
            self.mapped = false;
            let _ = xime_wl::ShmBuffer::destroy(&mut self.buf, &mut self.conn);
        }
        let out_id = self.outputs[out_idx].id;
        let surf = self.conn.alloc_id();
        proto::create_surface(&mut self.conn, self.comp, surf).map_err(|e| e.to_string())?;
        // 候选窗不吃鼠标事件：输入区设为空
        let region = self.conn.alloc_id();
        proto::create_region(&mut self.conn, self.comp, region).map_err(|e| e.to_string())?;
        proto::surface_set_input_region(&mut self.conn, surf, region).map_err(|e| e.to_string())?;
        proto::region_destroy(&mut self.conn, region).map_err(|e| e.to_string())?;

        let ls = self.conn.alloc_id();
        proto::layer_get_surface(
            &mut self.conn,
            self.shell,
            ls,
            surf,
            out_id,
            proto::LAYER_OVERLAY,
            NAMESPACE,
        )
        .map_err(|e| e.to_string())?;
        proto::layer_set_anchor(&mut self.conn, ls, proto::ANCHOR_TOP | proto::ANCHOR_LEFT)
            .map_err(|e| e.to_string())?;
        // -1：不占位、也不被顶栏等独占区推走。用默认的 0 时，Hyprland 会把
        // top 锚定的表面整体下压一个顶栏高度（实测 50px），候选窗离光标越来越远。
        proto::layer_set_exclusive_zone(&mut self.conn, ls, -1).map_err(|e| e.to_string())?;
        proto::layer_set_keyboard(&mut self.conn, ls, proto::KEYBOARD_NONE)
            .map_err(|e| e.to_string())?;
        proto::layer_set_size(&mut self.conn, ls, lw as u32, lh as u32)
            .map_err(|e| e.to_string())?;
        proto::layer_set_margin(&mut self.conn, ls, 0, 0, 0, 0).map_err(|e| e.to_string())?;
        // 首次提交（不带缓冲）→ 合成器回 configure，之后才能挂缓冲
        proto::surface_commit(&mut self.conn, surf).map_err(|e| e.to_string())?;

        self.surf = surf;
        self.ls = ls;
        self.on_output = Some(out_idx);
        // 新 surface 的尺寸就是这一帧的尺寸，configure 回来即可直接用
        self.last_size = (lw, lh);
        self.configured = false;
        Ok(())
    }
}
