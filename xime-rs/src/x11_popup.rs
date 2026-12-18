//! X11 自绘候选窗（fcitx5 DBus 前端专用）。
//!
//! 为什么需要它：DBus 前端默认把候选窗交给客户端自绘（协议里的
//! `ClientSideInputPanel`），观感由各应用自己的 Qt/GTK 主题决定——同一个输入法
//! 在终端、WPS、微信里长得完全不一样，而且普遍没有序号、间距也随应用变。
//!
//! 这里把 Wayland 那条已经调好的渲染链搬到 X11：默认同样走 Slint 软件渲染，
//! Canvas（`popup::measure` + `popup::paint`）只在 Slint 初始化失败或显式 opt-out 时回退。
//! 于是候选窗的外观回到 xime 自己手里，X11 和 Wayland 一致。
//!
//! 窗口形态：
//! - **override-redirect**：不进 WM、没有标题栏、不会被平铺，也不改变输入焦点；
//! - **depth 32（ARGB visual）**：圆角外是透明的，跟着合成器走，不用 Shape 扩展；
//! - 位置由 `SetCursorRect` 给的光标矩形算出，并夹到屏幕内。
//!
//! 线程模型：X11 连接放在独立线程，DBus 侧只通过 channel 发「显示/隐藏」。
//! 这样 zbus 的异步循环完全不受 X11 阻塞影响。
//!
//! 依赖只有 `x11rb`（纯 Rust，不引 C 库），维持「静态链接、运行时零依赖」。

use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use x11rb::connection::{Connection, RequestConnection};
use x11rb::wrapper::ConnectionExt as _;
use x11rb::protocol::xproto::{
    AtomEnum, ColormapAlloc, ConfigureWindowAux, ConnectionExt, CreateGCAux, CreateWindowAux,
    EventMask, Gcontext, ImageFormat, ImageOrder, PropMode, Screen, StackMode, VisualClass,
    Visualid, Window, WindowClass,
};
use x11rb::rust_connection::RustConnection;
use x11rb::protocol::Event;

use crate::config::{self, ConfigStore};
use crate::popup::{self, CandidateFrame, Mode, ShadowInsets, Style};
use crate::render::Canvas;
use crate::ui_slint::{shadow_window_pos_scaled, SharedSlint};

/// 候选条与光标行的间距：2px 时中文字形的下伸部分会被候选条压住，
/// 详情见 `layer_popup::GAP` 的注释。
const GAP: i32 = 6;

/// 光标矩形高度下限：客户端偶尔只上报 0/1，直接当底边会让候选条落在字行上。
const MIN_CURSOR_H: i32 = 16;
/// 一条横排最多展示几条：再多也会被屏幕宽度截掉
const MAX_ITEMS: usize = 9;
/// 窗口与屏幕边缘至少留这么多
const EDGE: i32 = 8;

pub struct Popup {
    tx: Sender<Cmd>,
}

enum Cmd {
    Show {
        /// 光标矩形（根窗口坐标）：x, y, w, h
        rect: (i32, i32, i32, i32),
        frame: CandidateFrame,
    },
    Hide,
}

impl Popup {
    /// 起一个 X11 线程并建好窗口。连不上、没有 ARGB visual、线程起不来都返回
    /// `None`——调用方据此回退到客户端自绘，不影响输入本身。
    pub fn spawn(config: Arc<ConfigStore>) -> Option<Popup> {
        let (tx, rx) = channel();
        let (ok_tx, ok_rx) = channel();
        let spawned = thread::Builder::new()
            .name("xime-x11-popup".into())
            .spawn(move || match Win::new(config) {
                Ok(mut win) => {
                    let _ = ok_tx.send(true);
                    win.run(rx);
                }
                Err(e) => {
                    eprintln!("xime-dbus: X11 自绘候选窗不可用（{e}），回退客户端自绘");
                    let _ = ok_tx.send(false);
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

    /// 离线探针（`--popup-x11-test`）用固定样式启动，不依赖磁盘配置。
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
        let _ = self.tx.send(Cmd::Show { rect, frame: frame.clone() });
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
        "x11"
    }
}

struct Win {
    conn: RustConnection,
    win: Window,
    gc: Gcontext,
    depth: u8,
    screen_w: i32,
    screen_h: i32,
    config: Arc<ConfigStore>,
    /// Slint 渲染请求要携带的缩放因子（来自 XIME_SCALE，默认 1.0）。
    scale: f32,
    size: (u16, u16),
    mapped: bool,
    pixels: Vec<u32>,
    /// Slint 离屏渲染器，默认启用；`XIME_POPUP_RENDER=canvas` 时置 None 走位图图集。
    ui: Option<SharedSlint>,
}

impl Win {
    fn new(config: Arc<ConfigStore>) -> Result<Win, String> {
        let style = config.style();
        let (conn, screen_num) =
            x11rb::connect(None).map_err(|e| format!("连不上 X11: {e}"))?;
        let setup = conn.setup();
        // 像素按 u32 直接投递，要求服务器是低位字节序（x86 / arm64 都满足）
        if setup.image_byte_order != ImageOrder::LSB_FIRST {
            return Err("X 服务器是大端序，暂不支持".into());
        }
        let screen: &Screen = &setup.roots[screen_num];
        let (screen_w, screen_h) = (screen.width_in_pixels as i32, screen.height_in_pixels as i32);
        let (depth, visual) = pick_visual(screen)
            .ok_or("找不到 depth 32 的 ARGB visual（没有合成器？）")?;

        let cmap = conn.generate_id().map_err(|e| e.to_string())?;
        conn.create_colormap(ColormapAlloc::NONE, cmap, screen.root, visual)
            .map_err(|e| e.to_string())?;

        let win = conn.generate_id().map_err(|e| e.to_string())?;
        let aux = CreateWindowAux::new()
            .override_redirect(1u32)
            .background_pixel(0)
            .border_pixel(0)
            .colormap(cmap)
            .event_mask(EventMask::EXPOSURE);
        conn.create_window(
            depth,
            win,
            screen.root,
            0,
            0,
            1,
            1,
            0,
            WindowClass::INPUT_OUTPUT,
            visual,
            &aux,
        )
        .map_err(|e| e.to_string())?;

        // 起个名字：override-redirect 窗口不进 WM，但名字会让 `xwininfo -root -tree`
        // 一眼能认出来，端到端测试也靠它定位自绘窗（否则只能遍历窗口猜哪个是）。
        let _ = conn.change_property8(
            PropMode::REPLACE,
            win,
            AtomEnum::WM_NAME,
            AtomEnum::STRING,
            b"xime-popup",
        );
        let _ = conn.change_property8(
            PropMode::REPLACE,
            win,
            AtomEnum::WM_CLASS,
            AtomEnum::STRING,
            b"xime\0Xime\0",
        );

        let gc = conn.generate_id().map_err(|e| e.to_string())?;
        conn.create_gc(gc, win, &CreateGCAux::new())
            .map_err(|e| e.to_string())?;
        conn.flush().map_err(|e| e.to_string())?;

        // 借用到这里结束，才允许把 conn 移进结构体
        let _ = screen;

        // 渲染后端：默认 Slint 软件渲染（系统字体 + HiDPI），与 Wayland 前端一致。
        // Canvas 位图图集只作初始化失败回退，或显式 XIME_POPUP_RENDER=canvas 时启用。
        // 两条路产物都是 ARGB8888 的 Vec<u32>，后续 configure_window / blit 不用改。
        let backend = std::env::var("XIME_POPUP_RENDER")
            .ok()
            .map(|v| v.trim().to_ascii_lowercase());
        let force_canvas = matches!(backend.as_deref(), Some("canvas" | "legacy" | "atlas"));
        let scale = std::env::var("XIME_SCALE")
            .ok()
            .and_then(|s| s.parse::<f32>().ok())
            .filter(|v| v.is_finite() && *v > 0.0)
            .unwrap_or(1.0);
        let ui = if force_canvas {
            None
        } else {
            match SharedSlint::get(scale, &style) {
                Some(u) => {
                    eprintln!("xime-dbus: 候选窗使用 Slint 软件渲染（scale={scale}）");
                    Some(u)
                }
                None => {
                    eprintln!("xime-dbus: Slint 初始化失败，候选窗回退 Canvas 位图图集");
                    None
                }
            }
        };

        Ok(Win {
            conn,
            win,
            gc,
            depth,
            screen_w,
            screen_h,
            config,
            scale,
            size: (1, 1),
            mapped: false,
            pixels: Vec::new(),
            ui,
        })
    }

    fn run(&mut self, rx: Receiver<Cmd>) {
        loop {
            // 没有点击事件要处理，但 EXPOSE 会要求重画（比如被遮挡后重现）
            loop {
                match self.conn.poll_for_event() {
                    Ok(Some(Event::Expose(e))) if e.count == 0 => {
                        let _ = self.blit();
                    }
                    Ok(Some(_)) => {}
                    Ok(None) => break,
                    Err(_) => return,
                }
            }
            match rx.recv_timeout(Duration::from_millis(50)) {
                Ok(Cmd::Show { rect, frame }) => {
                    let _ = self.show(rect, frame);
                }
                Ok(Cmd::Hide) => {
                    let _ = self.hide();
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
    }

    fn show(
        &mut self,
        rect: (i32, i32, i32, i32),
        frame: CandidateFrame,
    ) -> Result<(), String> {
        if frame.cands.is_empty() {
            return self.hide();
        }
        self.config.maybe_reload();
        let style = self.config.style();
        let trace = std::env::var_os("XIME_POPUP_TRACE").is_some();
        // 屏幕装不下就少显示几条：从尾部砍，但保证选中项一定在
        let mut shown = frame;
        if shown.cands.len() > MAX_ITEMS {
            shown.cands.truncate(MAX_ITEMS);
            shown.selected = shown.selected.min(MAX_ITEMS - 1);
        }
        let mode = shown.mode;
        let (mut w, mut h) = self.measure(&shown, &style);
        let max_w = self.screen_w - EDGE * 2;
        while shown.cands.len() > 1 && w > max_w && shown.cands.len() > shown.selected + 1 {
            shown.cands.pop();
            let (nw, nh) = self.measure(&shown, &style);
            w = nw;
            h = nh;
        }
        if w <= 0 || h <= 0 {
            return self.hide();
        }

        // 两条路径都产出 ARGB8888 的像素数组，尺寸也都在这里最终确定。
        let mut insets = ShadowInsets::ZERO;
        let rendered = match self.ui.as_ref() {
            Some(ui) => {
                // 切换提示走 .slint 的 osd 分支，不参与下面那轮「按真实宽度砍候选」：
                // 提示只有一个标签，砍无可砍。
                if mode == Mode::Osd {
                    match ui.render_osd(
                        shown.cands.first().map(String::as_str).unwrap_or(""),
                        self.scale,
                        &style,
                    ) {
                        Some((rw, rh, pixels, shadow)) => {
                            insets = shadow;
                            Some((rw, rh, pixels))
                        }
                        None => None,
                    }
                } else {
                    // 上面那轮裁剪用的是 Canvas 度量（atlas 18px 定宽），Slint 走系统字体、
                    // 还可能带 scale，实际宽度与估算并不一致——2x 下 6 条长候选实测画到
                    // 3236px，比 2560 的屏幕还宽，右侧直接被推出屏外。所以画完必须按**真实**
                    // 宽度再裁一次：从尾部丢候选重画，保证选中项还在。
                    let mut n = shown.cands.len();
                    let Some((mut rw, mut rh, mut pixels, mut shadow)) =
                        ui.render_frame(&shown, self.scale, &style)
                    else {
                        return self.hide();
                    };
                    while rw > max_w && n > 1 && n > shown.selected + 1 {
                        n -= 1;
                        shown.cands.truncate(n);
                        let Some((w2, h2, p2, s2)) =
                            ui.render_frame(&shown, self.scale, &style)
                        else {
                            return self.hide();
                        };
                        rw = w2;
                        rh = h2;
                        pixels = p2;
                        shadow = s2;
                    }
                    insets = shadow;
                    if trace {
                        eprintln!("xime-dbus: [popup] slint 渲染 {rw}x{rh}（上限 {max_w}）");
                    }
                    Some((rw, rh, pixels))
                }
            }
            None => None,
        };
        match rendered {
            Some((rw, rh, px)) => {
                if rw <= 0 || rh <= 0 {
                    return self.hide();
                }
                self.pixels = px;
                w = rw;
                h = rh;
            }
            // --legacy-ui、Slint 初始化失败或渲染线程退出：退回手写 Canvas
            None => {
                let mut canvas = Canvas::new(w, h);
                popup::paint(&mut canvas, &shown.cands, &style, mode);
                self.pixels = canvas.px;
                insets = ShadowInsets::ZERO;
            }
        }
        self.size = (w as u16, h as u16);

        let (cx, cy, _cw, ch) = rect;
        let ch = ch.max(MIN_CURSOR_H);
        let mut x = cx;
        let mut y = cy + ch + GAP;
        if y + h > self.screen_h - EDGE {
            // 光标贴着屏幕底部：翻到光标上方
            y = cy - h - GAP;
        }
        // 阴影缓冲左上角多出 (left, top) 留白：坐标向左上补偿让卡片本体贴齐光标
        let (wx, wy) = shadow_window_pos_scaled(x, y, insets, self.scale);
        x = wx.clamp(0, (self.screen_w - w).max(0));
        y = wy.clamp(0, (self.screen_h - h).max(0));

        self.conn
            .configure_window(
                self.win,
                &ConfigureWindowAux::new()
                    .x(x)
                    .y(y)
                    .width(self.size.0 as u32)
                    .height(self.size.1 as u32)
                    // override-redirect 窗口不受 WM 管理，想让它在最上面只能自己抬
                    .stack_mode(StackMode::ABOVE),
            )
            .map_err(|e| e.to_string())?;
        if !self.mapped {
            self.conn.map_window(self.win).map_err(|e| e.to_string())?;
            self.mapped = true;
        }
        self.blit()
    }

    fn hide(&mut self) -> Result<(), String> {
        if self.mapped {
            self.conn.unmap_window(self.win).map_err(|e| e.to_string())?;
            self.conn.flush().map_err(|e| e.to_string())?;
            self.mapped = false;
        }
        Ok(())
    }

    fn measure(&self, frame: &CandidateFrame, style: &Style) -> (i32, i32) {
        let probe = Canvas::new(1, 1);
        if frame.mode == Mode::Osd {
            return popup::measure_osd(
                &probe,
                frame.cands.first().map(String::as_str).unwrap_or(""),
                style,
            );
        }
        popup::measure(&probe, &frame.cands, style)
    }

    /// 把 `pixels` 送上屏。按 `max_request_bytes` 分横条投递，避免请求超长
    /// （九条候选的整窗约 150KB，正好在 256KB 边界上）。
    fn blit(&mut self) -> Result<(), String> {
        let (w, h) = self.size;
        if self.pixels.is_empty() || w == 0 || h == 0 {
            return Ok(());
        }
        let row_bytes = w as usize * 4;
        let all: &[u8] = unsafe {
            std::slice::from_raw_parts(
                self.pixels.as_ptr() as *const u8,
                self.pixels.len() * 4,
            )
        };
        let budget = self.conn.maximum_request_bytes().saturating_sub(64);
        let rows_per = (budget / row_bytes.max(1)).max(1);
        let mut row = 0usize;
        while row < h as usize {
            let n = rows_per.min(h as usize - row);
            let from = row * row_bytes;
            let to = from + n * row_bytes;
            self.conn
                .put_image(
                    ImageFormat::Z_PIXMAP,
                    self.win,
                    self.gc,
                    w,
                    n as u16,
                    0,
                    row as i16,
                    0,
                    self.depth,
                    &all[from..to],
                )
                .map_err(|e| e.to_string())?;
            row += n;
        }
        self.conn.flush().map_err(|e| e.to_string())?;
        Ok(())
    }
}

/// 找 depth 32 + ARGB 掩码的 TrueColor visual。合成器在的话一定有。
fn pick_visual(screen: &Screen) -> Option<(u8, Visualid)> {
    for d in &screen.allowed_depths {
        if d.depth != 32 {
            continue;
        }
        for v in &d.visuals {
            if v.class == VisualClass::TRUE_COLOR
                && v.red_mask == 0x00ff_0000
                && v.green_mask == 0x0000_ff00
                && v.blue_mask == 0x0000_00ff
            {
                return Some((d.depth, v.visual_id));
            }
        }
    }
    None
}
