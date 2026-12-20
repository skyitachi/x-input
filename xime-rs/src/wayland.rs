//! Wayland 原生输入法前端（`zwp_input_method_v2` / `zwp_input_method_v1`）。
//!
//! 负责 Wayland 协议握手、键盘抓取与回注（`consumed[]` / `vk_pressed[]` 记账）、
//! 候选窗 surface 渲染与 HiDPI 缩放；组字/选词/翻页/标点/中英状态机统一委托给
//! `crate::session`，与 DBus / IBus 前端共享同一份交互逻辑。

use crate::app_mode;
use crate::config;
use crate::dict;
use crate::keymap::{self, Keymap};
use crate::popup;
use crate::proto;
use crate::render::Canvas;
use crate::session::{self, page_range, CtxInner};
use crate::shm::Shm;
use crate::ui_slint;
use crate::wire::{self, Conn, Incoming, DISPLAY_ID};

const KEYMAP_FORMAT_XKB_V1: u32 = 1;
const KEY_RELEASED: u32 = 0;
const KEY_PRESSED: u32 = 1;
const CONSUMED_MAX: usize = 768;

/// 走哪一套 Wayland 输入法协议。
///
/// v2 是 wlroots 系（Hyprland/sway/labwc）的现状；KWin 6.6 仍停在 v1。
/// 两套协议对「候选窗放哪」「不消费的键怎么还回去」的做法完全不同，
/// 但按键路由、引擎、渲染是同一套——所以只在协议出入口分叉。
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Frontend {
    /// 自动：注册表里出现哪个用哪个（v2 优先）
    Auto,
    V2,
    V1,
}

impl Frontend {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Frontend::Auto => "auto",
            Frontend::V2 => "v2",
            Frontend::V1 => "v1",
        }
    }

    pub(crate) fn parse(s: &str) -> Option<Frontend> {
        match s {
            "auto" => Some(Frontend::Auto),
            "v2" | "input-method-v2" => Some(Frontend::V2),
            "v1" | "kwin" | "input-method-v1" => Some(Frontend::V1),
            _ => None,
        }
    }
}

pub(crate) struct Xime {
    conn: Conn,
    reg: u32,
    comp: u32,
    comp_ver: u32,
    shm_global: u32,
    seat: u32,
    im_manager: u32,
    vk_manager: u32,
    /// 主显示器（第一个 wl_output），用于读取整数 scale 作为回退
    output: u32,
    /// 分数缩放管理器（wp_fractional_scale_manager_v1），0 = 合成器不支持
    frac_scale_mgr: u32,
    /// 绑定到 popup surface 的分数缩放对象，收到 preferred_scale 事件
    frac_scale: u32,
    /// viewporter 全局（支持任意分数缩放的逻辑尺寸声明）
    viewporter: u32,
    /// 绑定到 popup surface 的 wp_viewport 对象
    viewport: u32,
    /// 当前缩放来源与值（逻辑→物理），Slint 与 shm 缓冲共用
    scale: f32,
    /// 是否用环境变量 XIME_SCALE 锁定了缩放（锁定后忽略合成器的 scale 事件）
    scale_locked: bool,
    im: u32,
    grab: u32,
    /// v2：已按 done 原子生效的激活态，以及待在下一个 done 提交的挂起态
    im_active: bool,
    im_pending_active: bool,
    im_pending_activate: bool,
    im_pending_content_type: Option<(u32, u32)>,
    popup_surf: u32,
    popup_role: u32,
    vk: u32,
    /// v2：虚拟键盘是否已上传过 keymap（未上传前发 key/modifiers 会触发协议错误）
    vk_ready: bool,
    /// v2：上次上传给虚拟键盘的原始 keymap，相同内容不重复上传，避免无谓重置 XKB 状态
    vk_keymap_raw: Vec<u8>,
    /// v2：当前在虚拟键盘上处于按下态的 keycode，deactivate 释放 grab 前必须补发松开
    vk_pressed: Vec<bool>,
    /// v2：最近一次同步给虚拟键盘的 (depressed, latched, locked, group)
    vk_mods: Option<(u32, u32, u32, u32)>,
    /// 最近一次收到按键事件的时间戳（毫秒），供 deactivate 补发松开事件复用同一时钟
    last_key_time: u32,
    /// 实际在用的协议（Auto 在注册表扫描时解析成 V1/V2）
    fe: Frontend,
    /// v1：zwp_input_method_v1 对象（KWin 直接给，没有 manager）
    im1: u32,
    /// v1：当前输入上下文 id，由合成器在 activate 事件里分配
    ctx: u32,
    /// v1：zwp_input_panel_v1 的注册表 name（延后到首次弹候选窗时才 bind）
    panel_global: u32,
    /// v1：候选窗角色 zwp_input_panel_v1（候选窗 surface 本身复用 popup_surf）
    panel: u32,
    /// v1：commit_state 给的最新 serial，commit_string / preedit_string 都要带上
    ctx_serial: u32,
    /// v1：最近一次 wl_keyboard.key 的 serial，转发按键时原样带回
    key_serial: u32,
    /// 注册表扫描的结束锚点（wl_callback）：到这一刻才能确定「到底拿到了哪套席位」
    sync_cb: u32,
    /// 扫描完发现没有任何输入法席位：退出码 1，避免静默占着单实例锁
    pub(crate) no_seat: bool,
    buf: Option<xime_wl::ShmBuffer>,
    visible: bool,
    done_serial: u32,
    /// 与 DBus / IBus 共用的输入会话状态（engine / en / page / sensitive / shift_pending / per-app 覆盖）
    sess: CtxInner,
    km: Option<Keymap>,
    keymap_raw: Vec<u8>,
    mods_depressed: u32,
    mods_latched: u32,
    mods_locked: u32,
    group: u32,
    consumed: Vec<bool>,
    /// 与 DBus / IBus 前端共享的中英态、简繁态与活跃应用覆盖。
    global: std::sync::Arc<session::Global>,
    /// 进程级共享配置：Wayland / DBus / popup 线程共用同一份。
    config: std::sync::Arc<config::ConfigStore>,
    /// 上一次同步的配置 generation，用于无锁快路径判断。
    cfg_gen: u64,
    /// 英文模式下完全透传按键，不做补全
    en_passthrough: bool,
    /// 当前焦点是终端（content_purpose=terminal）：英文模式退化为纯透传，中文模式照常组字
    terminal_purpose: bool,
    /// 调试钩子（XIME_SELFTEST）：激活后自动打一段拼音并上屏，只跑一次
    selftest_done: bool,
    inline_cands: bool,
    verbose: bool,
    style: popup::Style,
    running: bool,
    /// 仅测试用：跳过从宿主 `xime-im-state` 同步，避免并行单测被本机状态影响。
    test_no_shared_im: bool,
    /// Slint 候选窗渲染器。Some = 用 Slint，None = 手写 Canvas（--legacy-ui）。
    slint_ui: Option<ui_slint::SharedSlint>,
    /// 中英切换提示的到期时刻
    osd_deadline: Option<std::time::Instant>,
}

impl Xime {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        inline_cands: bool,
        verbose: bool,
        config: std::sync::Arc<config::ConfigStore>,
        global: std::sync::Arc<session::Global>,
        en_passthrough: bool,
        args: Vec<String>,
        use_slint: bool,
        fe: Frontend,
    ) -> Option<Xime> {
        let conn = match Conn::connect() {
            Ok(c) => c,
            Err(e) => {
                eprintln!("xime: 无法连接 Wayland 合成器（检查 WAYLAND_SOCKET / WAYLAND_DISPLAY / XDG_RUNTIME_DIR）: {e}");
                return None;
            }
        };
        dict::init();
        let variant = global.variant();
        let style = config.style();
        let cfg_gen = config.generation();
        let test_no_shared_im = args.iter().any(|a| a == "--test-no-shared-im");

        // 初始缩放：XIME_SCALE 环境变量优先（便于覆盖/测试）。
        let env_scale = std::env::var("XIME_SCALE")
            .ok()
            .and_then(|s| s.parse::<f32>().ok());
        let scale_locked = env_scale.is_some();
        let init_scale = env_scale.unwrap_or(1.0);

        let slint_ui = if use_slint {
            match ui_slint::SharedSlint::get(init_scale, &style) {
                Some(ui) => {
                    eprintln!(
                        "xime: 候选窗使用 Slint 软件渲染，初始 scale={init_scale}，形态={}",
                        style.layout.name()
                    );
                    Some(ui)
                }
                None => {
                    eprintln!("xime: Slint 初始化失败，回退到手写渲染");
                    None
                }
            }
        } else {
            None
        };
        Some(Xime {
            conn,
            reg: 0,
            comp: 0,
            comp_ver: 0,
            shm_global: 0,
            seat: 0,
            im_manager: 0,
            vk_manager: 0,
            output: 0,
            frac_scale_mgr: 0,
            frac_scale: 0,
            viewporter: 0,
            viewport: 0,
            scale: init_scale,
            scale_locked,
            im: 0,
            grab: 0,
            im_active: false,
            im_pending_active: false,
            im_pending_activate: false,
            im_pending_content_type: None,
            popup_surf: 0,
            popup_role: 0,
            vk: 0,
            vk_ready: false,
            vk_keymap_raw: Vec::new(),
            vk_pressed: vec![false; CONSUMED_MAX],
            vk_mods: None,
            last_key_time: 0,
            fe,
            im1: 0,
            ctx: 0,
            panel_global: 0,
            panel: 0,
            ctx_serial: 0,
            key_serial: 0,
            sync_cb: 0,
            no_seat: false,
            buf: None,
            visible: false,
            done_serial: 0,
            sess: CtxInner::new(variant),
            km: None,
            keymap_raw: Vec::new(),
            mods_depressed: 0,
            mods_latched: 0,
            mods_locked: 0,
            group: 0,
            consumed: vec![false; CONSUMED_MAX],
            config,
            cfg_gen,
            en_passthrough,
            terminal_purpose: false,
            selftest_done: false,
            inline_cands,
            verbose,
            style,
            global,
            running: true,
            test_no_shared_im,
            slint_ui,
            osd_deadline: None,
        })
    }

    fn log(&self, msg: &str) {
        if self.verbose {
            println!("xime: {msg}");
        }
    }

    /// 应用合成器报告的缩放。XIME_SCALE 锁定时忽略。变化时同步给 Slint，
    /// 若候选窗正显示则重渲染一帧，避免切换显示器后候选条尺寸不变。
    fn apply_scale(&mut self, scale: f32, source: &str) {
        if self.scale_locked {
            return;
        }
        if (scale - self.scale).abs() < 0.001 {
            return;
        }
        self.scale = scale;
        self.log(&format!("缩放 {scale:.3} ← {source}"));
        if self.visible {
            let cands = if self.eff_chinese() {
                self.sess.engine.cands.clone()
            } else {
                self.sess.en.cands.clone()
            };
            if !cands.is_empty() {
                let mode = if self.eff_chinese() {
                    popup::Mode::Zh
                } else {
                    popup::Mode::En
                };
                let _ = self.popup_update(&cands, mode);
            }
        }
    }

    pub(crate) fn run(&mut self) -> std::io::Result<()> {
        self.reg = self.conn.alloc_id();
        proto::get_registry(&mut self.conn, self.reg)?;
        self.sync_cb = self.conn.alloc_id();
        proto::sync(&mut self.conn, self.sync_cb)?;

        while self.running {
            while let Some(m) = self.conn.next_msg() {
                if let Err(e) = self.dispatch(m) {
                    eprintln!("xime: 协议错误: {e}");
                    return Err(e);
                }
            }
            if !self.running {
                break;
            }
            let timeout = match self.osd_deadline {
                Some(deadline) => {
                    let now = std::time::Instant::now();
                    if now >= deadline {
                        self.osd_deadline = None;
                        self.popup_hide()?;
                        0
                    } else {
                        (deadline - now).as_millis().clamp(1, i32::MAX as u128) as i32
                    }
                }
                None => -1,
            };
            if self.conn.wait(timeout)? {
                self.conn.fill()?;
            }
        }
        Ok(())
    }

    fn dispatch(&mut self, mut m: Incoming) -> std::io::Result<()> {
        if std::env::var_os("XIME_TRACE").is_some() {
            eprintln!("trace: obj={} opcode={}", m.obj, m.opcode);
        }
        if m.obj == DISPLAY_ID && m.opcode == 0 {
            let _obj = m.args.u32();
            let code = m.args.u32();
            let msg = m.args.string().unwrap_or_default();
            eprintln!("xime: 合成器报告协议错误 code={code}: {msg}");
            self.running = false;
            return Ok(());
        }
        if m.obj == self.reg {
            if m.opcode == 0 {
                let name = m.args.u32();
                let iface = m.args.string().unwrap_or_default();
                let version = m.args.u32();
                self.on_global(name, &iface, version)?;
            }
            return Ok(());
        }
        if self.sync_cb != 0 && m.obj == self.sync_cb && m.opcode == 0 {
            self.after_registry();
            return Ok(());
        }
        if self.im != 0 && m.obj == self.im {
            return self.on_im(m.opcode, &mut m);
        }
        if self.im1 != 0 && m.obj == self.im1 {
            return self.on_im1(m.opcode, &mut m);
        }
        if self.ctx != 0 && m.obj == self.ctx {
            return self.on_ctx1(m.opcode, &mut m);
        }
        if self.grab != 0 && m.obj == self.grab {
            return if self.fe == Frontend::V1 {
                self.on_kb1(m.opcode, &mut m)
            } else {
                self.on_grab(m.opcode, &mut m)
            };
        }
        if self.popup_role != 0 && m.obj == self.popup_role {
            if m.opcode == 0 && self.verbose {
                let (x, y, w, h) = (m.args.i32(), m.args.i32(), m.args.i32(), m.args.i32());
                println!("xime: 光标矩形 {x},{y} {w}x{h}");
            }
            return Ok(());
        }
        if self.output != 0 && m.obj == self.output {
            if m.opcode == 3 {
                let factor = m.args.i32();
                if factor > 0 {
                    self.apply_scale(factor as f32, "wl_output");
                }
            }
            return Ok(());
        }
        if self.frac_scale != 0 && m.obj == self.frac_scale {
            if m.opcode == 0 {
                let v = m.args.u32();
                if v > 0 {
                    self.apply_scale(v as f32 / 120.0, "fractional-scale");
                }
            }
            return Ok(());
        }
        Ok(())
    }

    fn on_global(&mut self, name: u32, iface: &str, version: u32) -> std::io::Result<()> {
        match iface {
            proto::IFACE_COMPOSITOR => {
                self.comp_ver = version.min(4);
                self.comp = self.conn.alloc_id();
                proto::bind(
                    &mut self.conn,
                    self.reg,
                    name,
                    iface,
                    self.comp_ver,
                    self.comp,
                )?;
            }
            proto::IFACE_SHM => {
                self.shm_global = self.conn.alloc_id();
                proto::bind(&mut self.conn, self.reg, name, iface, 1, self.shm_global)?;
            }
            proto::IFACE_SEAT => {
                self.seat = self.conn.alloc_id();
                proto::bind(
                    &mut self.conn,
                    self.reg,
                    name,
                    iface,
                    version.min(5),
                    self.seat,
                )?;
            }
            proto::IFACE_INPUT_METHOD => {
                if self.fe != Frontend::V1 {
                    self.fe = Frontend::V2;
                    self.im_manager = self.conn.alloc_id();
                    proto::bind(&mut self.conn, self.reg, name, iface, 1, self.im_manager)?;
                }
            }
            proto::IFACE_INPUT_METHOD_V1 => {
                if self.fe == Frontend::Auto {
                    self.fe = Frontend::V1;
                }
                if self.fe == Frontend::V1 {
                    self.im1 = self.conn.alloc_id();
                    proto::bind(&mut self.conn, self.reg, name, iface, 1, self.im1)?;
                    self.log(&format!(
                        "使用 input-method {} 前端（KWin）",
                        self.fe.label()
                    ));
                }
            }
            proto::IFACE_INPUT_PANEL => {
                self.panel_global = name;
                self.log("记录 zwp_input_panel_v1（候选窗角色，用到时再 bind）");
                return Ok(());
            }
            proto::IFACE_VIRTUAL_KEYBOARD => {
                self.vk_manager = self.conn.alloc_id();
                proto::bind(&mut self.conn, self.reg, name, iface, 1, self.vk_manager)?;
            }
            proto::IFACE_OUTPUT => {
                if self.output == 0 {
                    self.output = self.conn.alloc_id();
                    proto::bind(
                        &mut self.conn,
                        self.reg,
                        name,
                        iface,
                        version.min(4),
                        self.output,
                    )?;
                }
            }
            proto::IFACE_FRACTIONAL_SCALE => {
                self.frac_scale_mgr = self.conn.alloc_id();
                proto::bind(
                    &mut self.conn,
                    self.reg,
                    name,
                    iface,
                    1,
                    self.frac_scale_mgr,
                )?;
            }
            proto::IFACE_VIEWPORTER => {
                self.viewporter = self.conn.alloc_id();
                proto::bind(&mut self.conn, self.reg, name, iface, 1, self.viewporter)?;
            }
            _ => {
                self.log(&format!("忽略全局对象 {iface} v{version}"));
                return Ok(());
            }
        }
        self.log(&format!("绑定 {iface} v{version}"));
        self.try_init()
    }

    fn after_registry(&mut self) {
        if self.im_manager != 0 || self.im1 != 0 {
            self.log(&format!("协议前端确定：{}", self.fe.label()));
            return;
        }
        self.no_seat = true;
        self.running = false;
        eprintln!(
            "xime: 合成器没有给出输入法席位（没有 zwp_input_method_v2，也没有 zwp_input_method_v1）"
        );
        if wire::inherited_socket_str().is_some() {
            eprintln!(
                "xime: 本次是被合成器拉起的（WAYLAND_SOCKET），却没有拿到席位 → 请确认桌面条目带了 X-KDE-Wayland-VirtualKeyboard=true"
            );
        } else {
            eprintln!(
                "xime: 本次是自行连接的普通客户端。KDE 下 KWin 只把 zwp_input_method_v1 交给它自己拉起的进程，"
            );
            eprintln!(
                "xime: 手工执行 `xime &` 在 KDE 上拿不到席位；改用 xime-switch xime（写 kwinrc 的 [Wayland] InputMethod）"
            );
        }
        if self.fe == Frontend::V2 {
            eprintln!(
                "xime: 当前指定了 --frontend v2，但这个合成器没有 zwp_input_method_manager_v2（KDE 请用 v1/auto）"
            );
        }
    }

    fn try_init(&mut self) -> std::io::Result<()> {
        if self.im != 0 || self.im_manager == 0 || self.seat == 0 {
            return Ok(());
        }
        let id = self.conn.alloc_id();
        proto::im_get_input_method(&mut self.conn, self.im_manager, self.seat, id)?;
        self.im = id;
        self.log("已获取输入法实例");
        Ok(())
    }

    fn on_im(&mut self, opcode: u16, m: &mut Incoming) -> std::io::Result<()> {
        match opcode {
            0 => {
                self.log("activate (pending)");
                self.im_pending_active = true;
                self.im_pending_activate = true;
                self.im_pending_content_type = Some((0, 0));
            }
            1 => {
                self.log("deactivate (pending)");
                self.im_pending_active = false;
            }
            4 => {
                let hint = m.args.u32();
                let purpose = m.args.u32();
                self.im_pending_content_type = Some((hint, purpose));
            }
            5 => {
                self.done_serial += 1;
                self.apply_im_done()?;
            }
            6 => {
                eprintln!(
                    "xime: 合成器报告 input-method 不可用（很可能已有另一个输入法占用了这个 seat）"
                );
                self.running = false;
            }
            _ => {}
        }
        Ok(())
    }

    fn apply_im_done(&mut self) -> std::io::Result<()> {
        if self.im_pending_active {
            if !self.im_active || self.im_pending_activate {
                self.log("activate (done)");
                self.im_active = true;
                self.im_pending_activate = false;
                self.apply_app_mode();
                self.sess.reset_all();
                self.sess.shift_pending = false;
                self.consumed.fill(false);
                self.popup_hide()?;
                self.popup_create()?;
                if self.grab == 0 {
                    let id = self.conn.alloc_id();
                    proto::im_grab_keyboard(&mut self.conn, self.im, id)?;
                    self.grab = id;
                }
                let (hint, purpose) = self.im_pending_content_type.take().unwrap_or((0, 0));
                self.apply_content_type(hint, purpose)?;
                self.send_preedit("", 0)?;
            } else if let Some((hint, purpose)) = self.im_pending_content_type.take() {
                self.apply_content_type(hint, purpose)?;
            }
            return Ok(());
        }

        self.im_pending_activate = false;
        self.im_pending_content_type = None;
        if self.im_active || self.grab != 0 {
            self.log("deactivate (done)");
            self.im_active = false;
            self.sess.sensitive = false;
            self.terminal_purpose = false;
            self.global.set_active_override(None);
            self.sess.reset_all();
            self.sess.shift_pending = false;
            self.consumed.fill(false);
            self.popup_hide()?;

            self.vk_release_pressed()?;

            if self.grab != 0 {
                let _ = proto::im_grab_release(&mut self.conn, self.grab);
                self.grab = 0;
            }

            self.vk_clear_depressed_modifiers()?;
            self.mods_depressed = 0;
            self.mods_latched = 0;
            self.send_preedit("", 0)?;
        }
        Ok(())
    }

    fn on_keymap(&mut self, m: &mut Incoming) -> std::io::Result<()> {
        let _format = m.args.u32();
        let fd = self.conn.take_fd();
        let size = m.args.u32() as usize;
        if fd < 0 || size == 0 {
            return Ok(());
        }
        let raw = read_fd(fd, size);
        unsafe { libc::close(fd) };
        if let Ok(bytes) = raw {
            let text = String::from_utf8_lossy(&bytes).into_owned();
            self.log(&format!(
                "keymap 事件：声明 {size} 字节，实读 {} 字节",
                bytes.len()
            ));
            match Keymap::parse(&text) {
                Some(k) => {
                    self.log(&format!("keymap 已解析（{} 键）", k.count()));
                    self.km = Some(k);
                    self.keymap_raw = bytes;
                }
                None => {
                    let head: String = text.chars().take(40).collect();
                    if self.km.is_some() {
                        self.log(&format!(
                            "keymap 解析失败（开头: {head:?}），继续沿用上一份 keymap"
                        ));
                    } else {
                        self.log(&format!(
                            "keymap 解析失败（开头: {head:?}），回退内置 US 布局"
                        ));
                        self.km = Some(Keymap::us_layout());
                    }
                    if std::env::var_os("XIME_DUMP_KEYMAP").is_some() {
                        let _ = std::fs::write("/tmp/xime-keymap-fail.txt", &text);
                    }
                    if self.keymap_raw.is_empty() && !bytes.is_empty() {
                        self.keymap_raw = bytes;
                    }
                }
            }
        }
        if self.fe != Frontend::V1 {
            let raw = self.keymap_raw.clone();
            if !raw.is_empty() {
                self.vk_send_keymap(&raw)?;
            }
        }
        Ok(())
    }

    fn on_im1(&mut self, opcode: u16, m: &mut Incoming) -> std::io::Result<()> {
        match opcode {
            0 => {
                let ctx = m.args.u32();
                self.ctx = ctx;
                self.ctx_serial = 0;
                self.key_serial = 0;
                self.apply_app_mode();
                self.sess.reset_all();
                self.consumed.iter_mut().for_each(|c| *c = false);
                self.log(&format!("activate（v1, ctx={ctx:#x}）"));
                self.popup_create()?;
                if self.grab == 0 {
                    let kb = self.conn.alloc_id();
                    proto::ctx_grab_keyboard(&mut self.conn, self.ctx, kb)?;
                    self.grab = kb;
                    self.log("已抓取键盘（v1）");
                }
                self.send_preedit("", 0)?;
            }
            1 => {
                let ctx = m.args.u32();
                self.log(&format!("deactivate（v1, ctx={ctx:#x}）"));
                self.global.set_active_override(None);
                self.sess.reset_all();
                self.popup_hide()?;
                if ctx != 0 {
                    proto::ctx_destroy(&mut self.conn, ctx)?;
                }
                self.ctx = 0;
                self.grab = 0;
                self.ctx_serial = 0;
            }
            _ => {}
        }
        Ok(())
    }

    fn on_ctx1(&mut self, opcode: u16, m: &mut Incoming) -> std::io::Result<()> {
        match opcode {
            0 => {
                if self.verbose {
                    let text = m.args.string().unwrap_or_default();
                    let cursor = m.args.u32();
                    let anchor = m.args.u32();
                    self.log(&format!(
                        "surrounding_text（cursor={cursor} anchor={anchor}）: {text:?}"
                    ));
                }
            }
            1 => {
                self.log("reset");
                self.sess.reset_all();
                self.popup_hide()?;
                self.send_preedit("", 0)?;
            }
            2 => {
                let hint = m.args.u32();
                let purpose = m.args.u32();
                self.apply_content_type(hint, purpose)?;
            }
            3 => {}
            4 => {
                self.ctx_serial = m.args.u32();
                self.log(&format!("commit_state serial={}", self.ctx_serial));
                if self.grab == 0 && self.ctx != 0 {
                    let kb = self.conn.alloc_id();
                    proto::ctx_grab_keyboard(&mut self.conn, self.ctx, kb)?;
                    self.grab = kb;
                    self.log("已抓取键盘（v1）");
                    self.send_preedit("", 0)?;
                }
            }
            5 => {}
            _ => {}
        }
        Ok(())
    }

    fn on_kb1(&mut self, opcode: u16, m: &mut Incoming) -> std::io::Result<()> {
        match opcode {
            0 => self.on_keymap(m)?,
            1 | 2 => {}
            3 => {
                let serial = m.args.u32();
                let time = m.args.u32();
                let key = m.args.u32();
                let state = m.args.u32();
                self.key_serial = serial;
                self.log(&format!("key code={key} state={state}"));
                self.on_key(time, key, state)?;
            }
            4 => {
                let _serial = m.args.u32();
                self.mods_depressed = m.args.u32();
                self.mods_latched = m.args.u32();
                self.mods_locked = m.args.u32();
                self.group = m.args.u32();
                if self.ctx != 0 {
                    proto::ctx_modifiers(
                        &mut self.conn,
                        self.ctx,
                        self.key_serial,
                        self.mods_depressed,
                        self.mods_latched,
                        self.mods_locked,
                        self.group,
                    )?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn on_grab(&mut self, opcode: u16, m: &mut Incoming) -> std::io::Result<()> {
        match opcode {
            0 => self.on_keymap(m)?,
            1 => {
                let _serial = m.args.u32();
                let time = m.args.u32();
                let key = m.args.u32();
                let state = m.args.u32();
                self.log(&format!("key code={key} state={state}"));
                self.on_key(time, key, state)?;
            }
            2 => {
                let _serial = m.args.u32();
                self.mods_depressed = m.args.u32();
                self.mods_latched = m.args.u32();
                self.mods_locked = m.args.u32();
                self.group = m.args.u32();
                self.vk_sync_modifiers(
                    self.mods_depressed,
                    self.mods_latched,
                    self.mods_locked,
                    self.group,
                )?;
            }
            3 => {
                let _rate = m.args.i32();
                let _delay = m.args.i32();
            }
            _ => {}
        }
        Ok(())
    }

    fn on_key(&mut self, time: u32, key: u32, state: u32) -> std::io::Result<()> {
        self.last_key_time = time;
        let idx = key as usize;
        self.sync_shared_im();
        // 简繁态可能被同进程 DBus 前端改过；set_variant 内部会判等，空转很便宜。
        self.sess.engine.set_variant(self.global.variant());

        if state == KEY_RELEASED {
            if idx < CONSUMED_MAX && self.consumed[idx] {
                self.consumed[idx] = false;
                if !self.sess.sensitive && is_shift_key(key) && self.sess.shift_pending {
                    self.sess.shift_pending = false;
                    self.toggle_language()?;
                }
            } else {
                self.forward_key(time, key, KEY_RELEASED)?;
            }
            return Ok(());
        }
        if state != KEY_PRESSED {
            return Ok(());
        }

        let sym = match &self.km {
            Some(km) => km.sym(key, self.mods_depressed),
            None => 0,
        };

        let has_cmd = self.mods_depressed
            & (keymap::MASK_CONTROL | keymap::MASK_MOD1 | keymap::MASK_MOD4)
            != 0;

        // 密码框（按下路径）：不进任何组字/切换逻辑，直接透传
        if self.sess.sensitive {
            self.forward_key(time, key, state)?;
            return Ok(());
        }

        // Shift 按下：先挂起，等松开时才知道是修饰键还是切换键
        if is_shift_key(key) && !has_cmd {
            self.sess.shift_pending = true;
            self.consume_key(idx);
            return Ok(());
        }
        self.sess.shift_pending = false;

        // Ctrl+Shift+F：简体 / 繁体切换（与 fcitx5 同组按键）
        if self.eff_chinese() && is_variant_toggle(sym, self.mods_depressed) {
            let v = self.global.toggle_variant();
            self.sess.engine.set_variant(v);
            self.sess.page = 0;
            self.refresh()?;
            self.consume_key(idx);
            self.log(&format!("输出形态切换为{}", v.label()));
            return Ok(());
        }

        if has_cmd {
            self.forward_key(time, key, state)?;
            return Ok(());
        }

        let page_size = self.style.max_items();

        // 英文模式：透传或委托给 session::key_en_with
        if !self.eff_chinese() {
            if self.en_passthrough || self.terminal_purpose {
                self.forward_key(time, key, state)?;
                return Ok(());
            }
            let st_mods = if self.caps_on() {
                session::ST_CAPSLOCK
            } else {
                0
            };
            let out = session::key_en_with(&mut self.sess, sym, st_mods, page_size);
            return self.apply_session_outcome(out, time, key, state);
        }

        // 中文模式下 Shift + 字母：委托 session::commit_upper_with 上屏大写
        if self.mods_depressed & keymap::MASK_SHIFT != 0 {
            if let Some(ch) = session::ascii_letter(sym) {
                let out = session::commit_upper_with(&mut self.sess, ch, page_size);
                return self.apply_session_outcome(out, time, key, state);
            }
        }

        // 中文模式其余按键：统一委托给 session::key_zh_with（Wayland 沿用回车提交原拼音）
        let out = session::key_zh_with(&mut self.sess, sym, page_size, true);
        self.apply_session_outcome(out, time, key, state)
    }

    /// 将 `session` 状态机产出的 `Outcome` 落地到 Wayland 协议动作（上屏 / 刷新 / 消费或回注）。
    fn apply_session_outcome(
        &mut self,
        out: session::Outcome,
        time: u32,
        key: u32,
        state: u32,
    ) -> std::io::Result<()> {
        if let Some(text) = out.commit {
            self.commit_text(&text)?;
        } else if out.ui.is_some() {
            self.refresh()?;
        }
        if out.consumed {
            self.consume_key(key as usize);
        } else {
            self.forward_key(time, key, state)?;
        }
        Ok(())
    }

    fn consume_key(&mut self, idx: usize) {
        if idx < CONSUMED_MAX {
            self.consumed[idx] = true;
        }
    }

    fn caps_on(&self) -> bool {
        (self.mods_locked | self.mods_depressed) & keymap::MASK_LOCK != 0
    }

    fn sync_shared_im(&mut self) {
        if self.test_no_shared_im {
            return;
        }
        let Some(zh) = self.global.sync_shared_changed() else {
            return;
        };
        self.sess.reset_all();
        let _ = self.popup_hide();
        self.log(if zh {
            "同步为中文（另一前端切换）"
        } else if self.en_passthrough {
            "同步为英文（直通，另一前端切换）"
        } else {
            "同步为英文（前缀补全，另一前端切换）"
        });
    }

    fn eff_chinese(&self) -> bool {
        self.sess
            .chinese_override
            .unwrap_or_else(|| self.global.chinese())
    }

    /// 按「用户记忆 > [apps] 规则」求某程序的默认中英状态。
    fn app_override(&self, program: Option<&str>) -> Option<bool> {
        program.and_then(|p| app_mode::get(p).or_else(|| self.config.app_default(p)))
    }

    fn apply_app_mode(&mut self) {
        // 切窗口时也检查配置：用户刚改完 [apps] 后切换到另一个应用应立即生效。
        self.sync_config();
        let program = crate::app_name::current();
        let override_ = self.app_override(program.as_deref());
        if let Some(p) = &program {
            self.log(&format!(
                "焦点应用 {p}（{}）→ {}",
                crate::app_name::last()
                    .map(|(_, s)| s.label())
                    .unwrap_or("-"),
                match override_ {
                    Some(true) => "中文",
                    Some(false) => "英文",
                    None => "跟随全局",
                }
            ));
        }
        self.sess.program = program;
        self.sess.chinese_override = override_;
        // 同进程的 DBus 前端读同一份活跃覆盖，状态栏/OSD 才不会显示成另一个模式。
        self.global.set_active_override(override_);
    }

    fn toggle_language(&mut self) -> std::io::Result<()> {
        self.commit_selection()?;
        match self.sess.chinese_override {
            Some(cur) => {
                let now = !cur;
                self.sess.chinese_override = Some(now);
                if let Some(p) = &self.sess.program {
                    app_mode::set(p, now);
                }
                self.global.set_active_override(Some(now));
            }
            None => {
                self.global.toggle();
                self.global.set_active_override(None);
            }
        }
        self.sess.reset_all();
        self.popup_hide()?;
        self.osd_flash();
        let now = self.eff_chinese();
        self.log(if now {
            "切换到中文模式"
        } else if self.en_passthrough {
            "切换到英文模式（直通）"
        } else {
            "切换到英文模式（前缀补全）"
        });
        Ok(())
    }

    fn osd_flash(&mut self) {
        let label = if self.eff_chinese() { "中" } else { "EN" }.to_string();
        if self.popup_update(&[label], popup::Mode::Osd).is_ok() && self.visible {
            self.osd_deadline = Some(
                std::time::Instant::now() + std::time::Duration::from_millis(session::MODE_OSD_MS),
            );
        }
    }

    fn commit_selection(&mut self) -> std::io::Result<()> {
        let page_size = self.style.max_items();
        let zh = self.eff_chinese();
        if let Some(text) = session::commit_current(&mut self.sess, zh, page_size) {
            self.commit_text(&text)?;
        }
        Ok(())
    }

    fn selftest(&mut self) -> std::io::Result<()> {
        let Ok(s) = std::env::var("XIME_SELFTEST") else {
            return Ok(());
        };
        if self.selftest_done || s.is_empty() {
            return Ok(());
        }
        self.selftest_done = true;
        if !self.eff_chinese() {
            self.log("selftest: 英文模式，钩子不生效");
            return Ok(());
        }
        self.log(&format!("selftest: 输入 \"{s}\""));
        for ch in s.chars() {
            self.sess.engine.push_char(ch);
        }
        self.refresh()?;
        self.log(&format!(
            "selftest: 候选 {:?}",
            self.sess.engine.cands.iter().take(3).collect::<Vec<_>>()
        ));
        self.commit_selection()?;
        Ok(())
    }

    fn apply_content_type(&mut self, hint: u32, purpose: u32) -> std::io::Result<()> {
        let pw = purpose == 8 || purpose == 9;
        let term = purpose == 13 || purpose == 14;
        self.log(&format!("content_type: hint={hint} purpose={purpose}"));
        if pw && !self.sess.sensitive {
            self.sess.reset_all();
            self.popup_hide()?;
        }
        self.sess.sensitive = pw;
        self.terminal_purpose = term;
        self.selftest()
    }

    fn ready(&self) -> bool {
        match self.fe {
            Frontend::V1 => self.ctx != 0,
            _ => self.im != 0,
        }
    }

    fn send_preedit(&mut self, text: &str, cursor: i32) -> std::io::Result<()> {
        match self.fe {
            Frontend::V1 => {
                if self.ctx == 0 {
                    return Ok(());
                }
                proto::ctx_preedit(&mut self.conn, self.ctx, self.ctx_serial, text, "")
            }
            _ => {
                if self.im == 0 {
                    return Ok(());
                }
                proto::im_set_preedit(&mut self.conn, self.im, text, cursor, cursor)?;
                proto::im_commit(&mut self.conn, self.im, self.done_serial)
            }
        }
    }

    fn send_commit_string(&mut self, text: &str) -> std::io::Result<()> {
        match self.fe {
            Frontend::V1 => {
                if self.ctx == 0 {
                    return Ok(());
                }
                proto::ctx_commit_string(&mut self.conn, self.ctx, self.ctx_serial, text)
            }
            _ => {
                if self.im == 0 {
                    return Ok(());
                }
                proto::im_commit_string(&mut self.conn, self.im, text)
            }
        }
    }

    fn commit_text(&mut self, text: &str) -> std::io::Result<()> {
        if !self.ready() {
            return Ok(());
        }
        let serial = if self.fe == Frontend::V1 {
            self.ctx_serial
        } else {
            self.done_serial
        };
        self.log(&format!("commit \"{text}\" (serial={serial})"));
        if !text.is_empty() {
            self.send_commit_string(text)?;
        }
        self.send_preedit("", 0)?;
        self.sess.reset_all();
        self.popup_hide()?;
        Ok(())
    }

    fn sync_config(&mut self) {
        self.config.maybe_reload();
        xime_core::learning::maybe_reload();
        let gen = self.config.generation();
        if gen == self.cfg_gen {
            return;
        }
        self.cfg_gen = gen;
        self.style = self.config.style();
        if let Some(ui) = self.slint_ui.as_ref() {
            ui.reload(&self.style);
        }
        self.log(&format!(
            "配置已重载：主题={} 形态={}",
            self.style.theme.name,
            self.style.layout.name()
        ));
    }

    fn refresh(&mut self) -> std::io::Result<()> {
        if !self.ready() {
            return Ok(());
        }
        self.sync_config();
        if !self.eff_chinese() {
            return self.refresh_en();
        }
        if self.inline_cands {
            let s = self.sess.engine.inline_preedit();
            let len = s.len() as i32;
            self.send_preedit(&s, len)?;
            self.popup_hide()?;
            return Ok(());
        }
        let p = self.sess.engine.preedit.clone();
        let len = p.len() as i32;
        self.send_preedit(&p, len)?;

        let cands = self.sess.engine.cands.clone();
        if cands.is_empty() {
            self.popup_hide()?;
        } else {
            if self.sess.page > 0 && self.sess.page * self.style.max_items() >= cands.len() {
                self.sess.page = 0;
            }
            self.popup_update(&cands, popup::Mode::Zh)?;
        }
        Ok(())
    }

    fn refresh_en(&mut self) -> std::io::Result<()> {
        let p = self.sess.en.preedit().to_string();
        if p.is_empty() {
            if self.ready() {
                self.send_preedit("", 0)?;
            }
            return self.popup_hide();
        }
        let len = p.len() as i32;
        self.send_preedit(&p, len)?;

        let cands = self.sess.en.cands.clone();
        if cands.is_empty() || self.inline_cands {
            self.popup_hide()?;
        } else {
            self.popup_update(&cands, popup::Mode::En)?;
        }
        Ok(())
    }

    fn panel_ensure(&mut self) -> std::io::Result<()> {
        if self.panel != 0 || self.panel_global == 0 {
            return Ok(());
        }
        let id = self.conn.alloc_id();
        proto::bind(
            &mut self.conn,
            self.reg,
            self.panel_global,
            proto::IFACE_INPUT_PANEL,
            1,
            id,
        )?;
        self.panel = id;
        self.log("已绑定 zwp_input_panel_v1");
        Ok(())
    }

    fn popup_create(&mut self) -> std::io::Result<()> {
        if self.popup_surf != 0 || self.comp == 0 {
            return Ok(());
        }
        if self.fe == Frontend::V1 {
            self.panel_ensure()?;
            if self.panel == 0 {
                self.log("没有 zwp_input_panel_v1，候选窗只能走内联形态");
                return Ok(());
            }
        } else if self.im == 0 {
            return Ok(());
        }
        let surf = self.conn.alloc_id();
        proto::create_surface(&mut self.conn, self.comp, surf)?;

        let region = self.conn.alloc_id();
        proto::create_region(&mut self.conn, self.comp, region)?;
        proto::surface_set_input_region(&mut self.conn, surf, region)?;
        proto::region_destroy(&mut self.conn, region)?;

        let role = self.conn.alloc_id();
        if self.fe == Frontend::V1 {
            proto::panel_get_surface(&mut self.conn, self.panel, surf, role)?;
            proto::panel_set_overlay(&mut self.conn, role)?;
        } else {
            proto::im_get_popup(&mut self.conn, self.im, role, surf)?;
        }
        self.popup_surf = surf;
        self.popup_role = role;

        if self.frac_scale_mgr != 0 && !self.scale_locked {
            self.frac_scale = self.conn.alloc_id();
            proto::get_fractional_scale(
                &mut self.conn,
                self.frac_scale_mgr,
                surf,
                self.frac_scale,
            )?;
        }
        if self.viewporter != 0 {
            self.viewport = self.conn.alloc_id();
            proto::get_viewport(&mut self.conn, self.viewporter, surf, self.viewport)?;
        }

        proto::surface_commit(&mut self.conn, surf)?;
        self.log("候选窗 surface 已创建");
        Ok(())
    }

    fn popup_update(&mut self, cands: &[String], mode: popup::Mode) -> std::io::Result<()> {
        if self.popup_surf == 0 {
            return Ok(());
        }
        if mode != popup::Mode::Osd {
            self.osd_deadline = None;
        }
        let frame = if mode == popup::Mode::Osd {
            let label = cands.first().map(String::as_str).unwrap_or("");
            popup::CandidateFrame::osd(label)
        } else {
            let page_size = self.style.max_items().max(1);
            let total = cands.len();
            let page_index = if mode == popup::Mode::En {
                0
            } else {
                self.sess.page
            };
            let (start, end) = page_range(total, page_index, page_size);
            let preedit = if mode == popup::Mode::En {
                self.sess.en.preedit().to_string()
            } else if !self.sess.engine.preedit.is_empty() {
                self.sess.engine.preedit.clone()
            } else {
                self.sess.engine.input.clone()
            };
            popup::CandidateFrame {
                preedit,
                cands: cands[start..end].to_vec(),
                selected: 0,
                page_index,
                page_count: total.div_ceil(page_size).max(1),
                has_prev: page_index > 0,
                has_next: end < total,
                mode,
            }
        };
        if frame.cands.is_empty() {
            return self.popup_hide();
        }

        // 克隆的是轻量句柄（Sender），避免 `ui` 的借用挡住下面 `popup_hide(&mut self)`。
        let slint_ui = self.slint_ui.clone();
        let (w, h, pixels): (i32, i32, Vec<u32>) = match slint_ui.as_ref() {
            Some(ui) if frame.mode == popup::Mode::Osd => {
                let label = frame.cands[0].as_str();
                let Some((w, h, pixels, _insets)) = ui.render_osd(label, self.scale, &self.style)
                else {
                    return Ok(());
                };
                if w <= 0 || h <= 0 {
                    return Ok(());
                }
                (w, h, pixels)
            }
            Some(ui) => {
                let Some((w, h, pixels, _insets)) =
                    ui.render_frame(&frame, self.scale, &self.style)
                else {
                    return self.popup_hide();
                };
                if w <= 0 || h <= 0 {
                    return self.popup_hide();
                }
                (w, h, pixels)
            }
            None if frame.mode == popup::Mode::Osd => {
                let probe = Canvas::new(1, 1);
                let (w, h) = popup::measure_osd(&probe, &frame.cands[0], &self.style);
                if w <= 0 || h <= 0 {
                    return Ok(());
                }
                let mut c = Canvas::new(w, h);
                popup::paint(&mut c, &frame.cands, &self.style, frame.mode);
                (w, h, c.px)
            }
            None => {
                let probe = Canvas::new(1, 1);
                let (w, h) = popup::measure(&probe, &frame.cands, &self.style);
                if w <= 0 || h <= 0 {
                    return Ok(());
                }
                let mut c = Canvas::new(w, h);
                popup::paint(&mut c, &frame.cands, &self.style, frame.mode);
                (w, h, c.px)
            }
        };

        {
            let b = xime_wl::ShmBuffer::ensure(
                &mut self.buf,
                &mut self.conn,
                self.shm_global,
                "xime-popup",
                w,
                h,
            )?;
            b.shm.upload(&pixels);
        }
        if let Some(b) = &self.buf {
            proto::surface_attach(&mut self.conn, self.popup_surf, Some(b.buffer), 0, 0)?;
        }
        if self.viewport != 0 {
            let (lw, lh) = if self.slint_ui.is_some() {
                let s = self.scale.max(0.01);
                (
                    ((w as f32) / s).round().max(1.0) as i32,
                    ((h as f32) / s).round().max(1.0) as i32,
                )
            } else {
                (w, h)
            };
            proto::viewport_set_destination(&mut self.conn, self.viewport, lw, lh)?;
        }
        if self.comp_ver >= 4 {
            proto::surface_damage_buffer(&mut self.conn, self.popup_surf, 0, 0, w, h)?;
        } else {
            proto::surface_damage(&mut self.conn, self.popup_surf, 0, 0, w, h)?;
        }
        proto::surface_commit(&mut self.conn, self.popup_surf)?;
        self.visible = true;
        Ok(())
    }

    fn popup_hide(&mut self) -> std::io::Result<()> {
        if self.popup_surf == 0 || !self.visible {
            return Ok(());
        }
        proto::surface_attach(&mut self.conn, self.popup_surf, None, 0, 0)?;
        proto::surface_commit(&mut self.conn, self.popup_surf)?;
        self.visible = false;
        Ok(())
    }

    fn vk_ensure(&mut self) -> std::io::Result<()> {
        if self.vk != 0 || self.vk_manager == 0 || self.seat == 0 {
            return Ok(());
        }
        let id = self.conn.alloc_id();
        proto::vk_create(&mut self.conn, self.vk_manager, self.seat, id)?;
        self.vk = id;
        Ok(())
    }

    fn vk_send_keymap(&mut self, raw: &[u8]) -> std::io::Result<()> {
        if raw.is_empty() {
            return Ok(());
        }
        self.vk_ensure()?;
        if self.vk == 0 {
            return Ok(());
        }
        if self.vk_ready && self.vk_keymap_raw == raw {
            return Ok(());
        }
        let mut shm = Shm::new("xime-keymap", raw.len())?;
        shm.upload_bytes(raw);
        proto::vk_keymap(
            &mut self.conn,
            self.vk,
            KEYMAP_FORMAT_XKB_V1,
            shm.fd,
            raw.len() as u32,
        )?;
        self.vk_ready = true;
        self.vk_keymap_raw.clear();
        self.vk_keymap_raw.extend_from_slice(raw);
        self.vk_mods = None;
        self.vk_sync_modifiers(
            self.mods_depressed,
            self.mods_latched,
            self.mods_locked,
            self.group,
        )?;
        Ok(())
    }

    fn vk_sync_modifiers(
        &mut self,
        depressed: u32,
        latched: u32,
        locked: u32,
        group: u32,
    ) -> std::io::Result<()> {
        if self.vk == 0 || !self.vk_ready {
            return Ok(());
        }
        let next = (depressed, latched, locked, group);
        if self.vk_mods == Some(next) {
            return Ok(());
        }
        self.log(&format!(
            "vk 修饰键 depressed={depressed:#x} latched={latched:#x} locked={locked:#x} group={group}"
        ));
        proto::vk_modifiers(&mut self.conn, self.vk, depressed, latched, locked, group)?;
        self.vk_mods = Some(next);
        Ok(())
    }

    fn vk_release_pressed(&mut self) -> std::io::Result<()> {
        if self.vk == 0 || !self.vk_ready {
            self.vk_pressed.fill(false);
            return Ok(());
        }
        let time = self.last_key_time;
        for key in 0..self.vk_pressed.len() {
            if self.vk_pressed[key] {
                self.vk_pressed[key] = false;
                self.log(&format!("vk 失焦补发松开 key={key}"));
                proto::vk_key(&mut self.conn, self.vk, time, key as u32, KEY_RELEASED)?;
            }
        }
        Ok(())
    }

    fn vk_clear_depressed_modifiers(&mut self) -> std::io::Result<()> {
        if self.vk == 0 || !self.vk_ready {
            return Ok(());
        }
        if let Some((dep, lat, _, _)) = self.vk_mods {
            if dep != 0 || lat != 0 {
                self.vk_sync_modifiers(0, 0, self.mods_locked, self.group)?;
            }
        }
        Ok(())
    }

    fn forward_key(&mut self, time: u32, key: u32, state: u32) -> std::io::Result<()> {
        if self.fe == Frontend::V1 {
            if self.ctx == 0 {
                self.log(&format!("没有输入上下文，丢弃按键 {key}"));
                return Ok(());
            }
            self.log(&format!("ctx 回注 key={key} state={state}"));
            return proto::ctx_key(&mut self.conn, self.ctx, self.key_serial, time, key, state);
        }
        if self.vk == 0 || !self.vk_ready {
            self.log(&format!("vk 未就绪，丢弃按键 {key}"));
            return Ok(());
        }
        self.log(&format!("vk 回注 key={key} state={state}"));
        self.vk_sync_modifiers(
            self.mods_depressed,
            self.mods_latched,
            self.mods_locked,
            self.group,
        )?;
        let idx = key as usize;
        if idx < CONSUMED_MAX {
            self.vk_pressed[idx] = state == KEY_PRESSED;
        }
        proto::vk_key(&mut self.conn, self.vk, time, key, state)
    }
}

/// 从 fd 读满 size 字节（keymap 通常是 40KB 左右，一次读不完）
fn read_fd(fd: i32, size: usize) -> std::io::Result<Vec<u8>> {
    let mut buf = vec![0u8; size];
    let mut off = 0usize;
    while off < size {
        let n = unsafe {
            libc::pread(
                fd,
                buf[off..].as_mut_ptr() as *mut libc::c_void,
                size - off,
                off as i64,
            )
        };
        if n <= 0 {
            break;
        }
        off += n as usize;
    }
    buf.truncate(off);
    Ok(buf)
}

/// Shift 的 evdev keycode（左 42 / 右 54）
fn is_shift_key(key: u32) -> bool {
    key == 42 || key == 54
}

/// 简繁切换按键：Ctrl+Shift+F（与 fcitx5 一致）
fn is_variant_toggle(sym: u32, mods: u32) -> bool {
    let need = keymap::MASK_CONTROL | keymap::MASK_SHIFT;
    mods & need == need && (sym == b'f' as u32 || sym == b'F' as u32)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    struct RecordingSink {
        calls: Arc<Mutex<Vec<&'static str>>>,
    }

    impl session::PopupSink for RecordingSink {
        fn show_frame(&self, _rect: (i32, i32, i32, i32), _frame: &popup::CandidateFrame) {
            self.calls.lock().unwrap().push("show");
        }

        fn hide(&self) {
            self.calls.lock().unwrap().push("hide");
        }

        fn backend(&self) -> &'static str {
            "recording"
        }
    }

    #[test]
    fn simplified_traditional_toggle_key() {
        let both = keymap::MASK_CONTROL | keymap::MASK_SHIFT;
        assert!(is_variant_toggle(b'f' as u32, both));
        assert!(
            is_variant_toggle(b'F' as u32, both),
            "Shift 生效后 sym 是大写 F"
        );
        assert!(!is_variant_toggle(b'f' as u32, keymap::MASK_CONTROL));
        assert!(!is_variant_toggle(b'f' as u32, keymap::MASK_SHIFT));
        assert!(is_variant_toggle(b'f' as u32, both | keymap::MASK_MOD1));
        assert!(!is_variant_toggle(b'g' as u32, both));
        assert!(!is_variant_toggle(keymap::KS_SHIFT_L, both));
    }

    #[test]
    fn shift_keycode() {
        assert!(is_shift_key(42));
        assert!(is_shift_key(54));
        assert!(!is_shift_key(38));
        assert!(!is_shift_key(0));
    }

    #[test]
    fn page_range_bounds() {
        assert_eq!(page_range(20, 0, 6), (0, 6));
        assert_eq!(page_range(20, 1, 6), (6, 12));
        assert_eq!(page_range(20, 3, 6), (18, 20));
        assert_eq!(page_range(20, 4, 6), (20, 20));
        assert_eq!(page_range(0, 0, 6), (0, 0));
        assert_eq!(page_range(9, 0, 9), (0, 9));
        assert_eq!(page_range(9, 1, 9), (9, 9));
    }

    const TEST_KEYMAP: &str = r#"xkb_keymap {
xkb_keycodes "evdev" {
    <AE01> = 10; <AE02> = 11; <AE03> = 12; <AE04> = 13; <AE05> = 14;
    <AE06> = 15; <AE07> = 16; <AE08> = 17; <AE09> = 18; <AE10> = 19;
    <AD01> = 24; <AD02> = 25; <AD03> = 26; <AD04> = 27; <AD05> = 28;
    <AD06> = 29; <AD07> = 30; <AD08> = 31; <AD09> = 32; <AD10> = 33;
    <AC01> = 38; <AB03> = 54; <LFSH> = 50; <LCTL> = 37;
};
xkb_symbols "pc+us" {
    key <AE01> { [ 1, exclam ] };     key <AE02> { [ 2, at ] };
    key <AE03> { [ 3, numbersign ] }; key <AE04> { [ 4, dollar ] };
    key <AE05> { [ 5, percent ] };    key <AE06> { [ 6, asciicircum ] };
    key <AE07> { [ 7, ampersand ] };  key <AE08> { [ 8, asterisk ] };
    key <AE09> { [ 9, parenleft ] };  key <AE10> { [ 0, parenright ] };
    key <AD01> { [ q, Q ] };          key <AD02> { [ w, W ] };
    key <AD03> { [ e, E ] };          key <AD04> { [ r, R ] };
    key <AD05> { [ t, T ] };          key <AD06> { [ y, Y ] };
    key <AD07> { [ u, U ] };          key <AD08> { [ i, I ] };
    key <AD09> { [ o, O ] };          key <AD10> { [ p, P ] };
    key <AC01> { [ a, A ] };          key <AB03> { [ c, C ] };
    key <LFSH> { [ Shift_L, Shift_L ] };
    key <LCTL> { [ Control_L, Control_L ] };
};
};
"#;

    #[derive(Debug, PartialEq, Eq)]
    enum WireReq {
        ImGrab(u32),
        GrabRelease(u32),
        VkCreate(u32),
        VkKeymap(u32),
        VkKey {
            vk: u32,
            key: u32,
            state: u32,
        },
        VkMods {
            vk: u32,
            depressed: u32,
            latched: u32,
            locked: u32,
            group: u32,
        },
        Other {
            obj: u32,
            opcode: u16,
        },
    }

    fn make_test_xime() -> (Xime, Conn) {
        let mut sv = [0i32; 2];
        let r = unsafe { libc::socketpair(libc::AF_UNIX, libc::SOCK_STREAM, 0, sv.as_mut_ptr()) };
        assert_eq!(r, 0);
        dict::init();
        let config_store = config::ConfigStore::from_settings(
            config::Settings::default(),
            config::CliOverrides::default(),
        );
        let cfg_gen = config_store.generation();
        let style = popup::Style {
            layout: popup::Layout::Horizontal,
            cols: 6,
            dark: false,
            theme: config::Theme::default(),
        };
        let mut x = Xime {
            conn: Conn::from_fd(sv[0]),
            reg: 2,
            comp: 3,
            comp_ver: 4,
            shm_global: 4,
            seat: 5,
            im_manager: 6,
            vk_manager: 7,
            output: 0,
            frac_scale_mgr: 0,
            frac_scale: 0,
            viewporter: 0,
            viewport: 0,
            scale: 1.0,
            scale_locked: true,
            im: 8,
            grab: 0,
            config: config_store,
            cfg_gen,
            im_active: false,
            im_pending_active: false,
            im_pending_activate: false,
            im_pending_content_type: None,
            popup_surf: 0,
            popup_role: 0,
            vk: 0,
            vk_ready: false,
            vk_keymap_raw: Vec::new(),
            vk_pressed: vec![false; CONSUMED_MAX],
            vk_mods: None,
            last_key_time: 0,
            fe: Frontend::V2,
            im1: 0,
            ctx: 0,
            panel_global: 0,
            panel: 0,
            ctx_serial: 0,
            key_serial: 0,
            sync_cb: 0,
            no_seat: false,
            buf: None,
            visible: false,
            done_serial: 0,
            sess: CtxInner::new(crate::zh::Variant::Hans),
            km: None,
            keymap_raw: Vec::new(),
            mods_depressed: 0,
            mods_latched: 0,
            mods_locked: 0,
            group: 0,
            consumed: vec![false; CONSUMED_MAX],
            global: session::Global::with_initial(true, crate::zh::Variant::Hans, false, "test"),
            en_passthrough: true,
            terminal_purpose: false,
            selftest_done: true,
            inline_cands: true,
            verbose: false,
            style,
            running: true,
            test_no_shared_im: true,
            slint_ui: None,
            osd_deadline: None,
        };
        for _ in 0..8 {
            x.conn.alloc_id();
        }
        (x, Conn::from_fd(sv[1]))
    }

    fn pump(x: &mut Xime) {
        while x.conn.wait(0).unwrap_or(false) {
            x.conn.fill().expect("fill xime conn");
        }
        while let Some(m) = x.conn.next_msg() {
            x.dispatch(m).expect("dispatch msg");
        }
    }

    fn drain_server(
        srv: &mut Conn,
        im: u32,
        vk_mgr: u32,
        vk: &mut u32,
        grab: &mut u32,
    ) -> Vec<WireReq> {
        while srv.wait(0).unwrap_or(false) {
            let _ = srv.fill();
        }
        let mut out = Vec::new();
        while let Some(mut m) = srv.next_msg() {
            if m.obj == im && m.opcode == 5 {
                let id = m.args.u32();
                *grab = id;
                out.push(WireReq::ImGrab(id));
            } else if *grab != 0 && m.obj == *grab && m.opcode == 0 {
                out.push(WireReq::GrabRelease(m.obj));
            } else if m.obj == vk_mgr && m.opcode == 0 {
                let _seat = m.args.u32();
                let id = m.args.u32();
                *vk = id;
                out.push(WireReq::VkCreate(id));
            } else if *vk != 0 && m.obj == *vk && m.opcode == 0 {
                let _fmt = m.args.u32();
                let fd = srv.take_fd();
                if fd >= 0 {
                    unsafe { libc::close(fd) };
                }
                let _sz = m.args.u32();
                out.push(WireReq::VkKeymap(*vk));
            } else if *vk != 0 && m.obj == *vk && m.opcode == 1 {
                let _time = m.args.u32();
                let key = m.args.u32();
                let state = m.args.u32();
                out.push(WireReq::VkKey {
                    vk: *vk,
                    key,
                    state,
                });
            } else if *vk != 0 && m.obj == *vk && m.opcode == 2 {
                let depressed = m.args.u32();
                let latched = m.args.u32();
                let locked = m.args.u32();
                let group = m.args.u32();
                out.push(WireReq::VkMods {
                    vk: *vk,
                    depressed,
                    latched,
                    locked,
                    group,
                });
            } else {
                out.push(WireReq::Other {
                    obj: m.obj,
                    opcode: m.opcode,
                });
            }
        }
        out
    }

    fn send_grab_keymap(srv: &mut Conn, grab: u32, text: &str) {
        let bytes = text.as_bytes();
        let mut shm = Shm::new("test-km", bytes.len()).unwrap();
        shm.upload_bytes(bytes);
        let mut msg = wire::Msg::new();
        msg.u32(KEYMAP_FORMAT_XKB_V1)
            .fd(shm.fd)
            .u32(bytes.len() as u32);
        srv.send(grab, 0, &msg).unwrap();
    }

    fn send_grab_key(srv: &mut Conn, grab: u32, time: u32, key: u32, state: u32) {
        let mut msg = wire::Msg::new();
        msg.u32(1).u32(time).u32(key).u32(state);
        srv.send(grab, 1, &msg).unwrap();
    }

    fn send_grab_mods(srv: &mut Conn, grab: u32, dep: u32, lat: u32, lock: u32, grp: u32) {
        let mut msg = wire::Msg::new();
        msg.u32(1).u32(dep).u32(lat).u32(lock).u32(grp);
        srv.send(grab, 2, &msg).unwrap();
    }

    #[test]
    fn ctrl_release_clears_virtual_keyboard_modifiers() {
        let (mut x, mut srv) = make_test_xime();
        let mut vk = 0u32;
        let mut grab = 0u32;

        srv.send(x.im, 0, &wire::Msg::new()).unwrap();
        srv.send(x.im, 5, &wire::Msg::new()).unwrap();
        pump(&mut x);
        let _ = drain_server(&mut srv, x.im, x.vk_manager, &mut vk, &mut grab);
        assert_ne!(grab, 0);

        send_grab_keymap(&mut srv, grab, TEST_KEYMAP);
        pump(&mut x);
        let _ = drain_server(&mut srv, x.im, x.vk_manager, &mut vk, &mut grab);
        assert_ne!(vk, 0);

        send_grab_key(&mut srv, grab, 100, 29, KEY_PRESSED);
        send_grab_mods(&mut srv, grab, keymap::MASK_CONTROL, 0, 0, 0);
        send_grab_key(&mut srv, grab, 110, 46, KEY_PRESSED);
        send_grab_key(&mut srv, grab, 120, 46, KEY_RELEASED);
        send_grab_key(&mut srv, grab, 130, 29, KEY_RELEASED);
        send_grab_mods(&mut srv, grab, 0, 0, 0, 0);
        pump(&mut x);

        let reqs = drain_server(&mut srv, x.im, x.vk_manager, &mut vk, &mut grab);
        let mods: Vec<u32> = reqs
            .iter()
            .filter_map(|r| match r {
                WireReq::VkMods { depressed, .. } => Some(*depressed),
                _ => None,
            })
            .collect();
        assert_eq!(
            mods,
            vec![keymap::MASK_CONTROL, 0],
            "Ctrl 按下应同步 MASK_CONTROL，松开后必须归零"
        );
        assert_eq!(x.vk_mods, Some((0, 0, 0, 0)));
        assert!(!x.vk_pressed.iter().any(|&p| p));
    }

    #[test]
    fn deactivate_while_ctrl_held_releases_vk_keys_grab_and_modifiers_in_order() {
        let (mut x, mut srv) = make_test_xime();
        let mut vk = 0u32;
        let mut grab = 0u32;

        srv.send(x.im, 0, &wire::Msg::new()).unwrap();
        srv.send(x.im, 5, &wire::Msg::new()).unwrap();
        pump(&mut x);
        let _ = drain_server(&mut srv, x.im, x.vk_manager, &mut vk, &mut grab);

        send_grab_keymap(&mut srv, grab, TEST_KEYMAP);
        pump(&mut x);
        let _ = drain_server(&mut srv, x.im, x.vk_manager, &mut vk, &mut grab);

        send_grab_key(&mut srv, grab, 200, 29, KEY_PRESSED);
        send_grab_mods(
            &mut srv,
            grab,
            keymap::MASK_CONTROL,
            0,
            keymap::MASK_LOCK,
            1,
        );
        send_grab_key(&mut srv, grab, 210, 17, KEY_PRESSED);
        pump(&mut x);
        let _ = drain_server(&mut srv, x.im, x.vk_manager, &mut vk, &mut grab);
        assert!(x.vk_pressed[29] && x.vk_pressed[17]);

        let old_grab = grab;
        srv.send(x.im, 1, &wire::Msg::new()).unwrap();
        srv.send(x.im, 5, &wire::Msg::new()).unwrap();
        pump(&mut x);

        let reqs = drain_server(&mut srv, x.im, x.vk_manager, &mut vk, &mut grab);
        let rel_w = reqs
            .iter()
            .position(|r| {
                *r == WireReq::VkKey {
                    vk,
                    key: 17,
                    state: KEY_RELEASED,
                }
            })
            .expect("应补发 W(17) 松开");
        let rel_ctrl = reqs
            .iter()
            .position(|r| {
                *r == WireReq::VkKey {
                    vk,
                    key: 29,
                    state: KEY_RELEASED,
                }
            })
            .expect("应补发 Left Ctrl(29) 松开");
        let grab_rel = reqs
            .iter()
            .position(|r| *r == WireReq::GrabRelease(old_grab))
            .expect("应释放 keyboard grab");
        let clear_mods = reqs
            .iter()
            .position(|r| {
                *r == WireReq::VkMods {
                    vk,
                    depressed: 0,
                    latched: 0,
                    locked: keymap::MASK_LOCK,
                    group: 1,
                }
            })
            .expect("应在 grab 释放后清零 depressed/latched 并保留 locked/group");

        assert!(
            rel_w < grab_rel && rel_ctrl < grab_rel,
            "按键松开必须在释放 grab 前发出"
        );
        assert!(grab_rel < clear_mods, "修饰键清零必须在释放 grab 后发出");
        assert!(!x.vk_pressed.iter().any(|&p| p));
        assert_eq!(x.grab, 0);
    }

    #[test]
    fn focus_switch_deactivate_activate_same_done_keeps_grab_and_ctrl_tracking() {
        let (mut x, mut srv) = make_test_xime();
        let mut vk = 0u32;
        let mut grab = 0u32;

        srv.send(x.im, 0, &wire::Msg::new()).unwrap();
        srv.send(x.im, 5, &wire::Msg::new()).unwrap();
        pump(&mut x);
        let _ = drain_server(&mut srv, x.im, x.vk_manager, &mut vk, &mut grab);
        send_grab_keymap(&mut srv, grab, TEST_KEYMAP);
        pump(&mut x);
        let _ = drain_server(&mut srv, x.im, x.vk_manager, &mut vk, &mut grab);

        send_grab_key(&mut srv, grab, 300, 29, KEY_PRESSED);
        send_grab_mods(&mut srv, grab, keymap::MASK_CONTROL, 0, 0, 0);
        pump(&mut x);
        let _ = drain_server(&mut srv, x.im, x.vk_manager, &mut vk, &mut grab);

        let first_grab = grab;
        srv.send(x.im, 1, &wire::Msg::new()).unwrap();
        srv.send(x.im, 0, &wire::Msg::new()).unwrap();
        srv.send(x.im, 5, &wire::Msg::new()).unwrap();
        pump(&mut x);
        let switch_reqs = drain_server(&mut srv, x.im, x.vk_manager, &mut vk, &mut grab);
        assert!(
            !switch_reqs
                .iter()
                .any(|r| matches!(r, WireReq::GrabRelease(_))),
            "同帧切换输入框不应拆掉现有 grab"
        );
        assert_eq!(x.grab, first_grab);
        assert!(x.vk_pressed[29]);

        send_grab_key(&mut srv, grab, 320, 29, KEY_RELEASED);
        send_grab_mods(&mut srv, grab, 0, 0, 0, 0);
        pump(&mut x);
        let reqs = drain_server(&mut srv, x.im, x.vk_manager, &mut vk, &mut grab);
        assert!(reqs.contains(&WireReq::VkKey {
            vk,
            key: 29,
            state: KEY_RELEASED
        }));
        assert!(reqs.contains(&WireReq::VkMods {
            vk,
            depressed: 0,
            latched: 0,
            locked: 0,
            group: 0,
        }));
        assert!(!x.vk_pressed[29]);
    }

    #[test]
    fn shift_combo_release_clears_virtual_keyboard_shift_modifier() {
        let (mut x, mut srv) = make_test_xime();
        let mut vk = 0u32;
        let mut grab = 0u32;

        srv.send(x.im, 0, &wire::Msg::new()).unwrap();
        srv.send(x.im, 5, &wire::Msg::new()).unwrap();
        pump(&mut x);
        let _ = drain_server(&mut srv, x.im, x.vk_manager, &mut vk, &mut grab);
        send_grab_keymap(&mut srv, grab, TEST_KEYMAP);
        pump(&mut x);
        let _ = drain_server(&mut srv, x.im, x.vk_manager, &mut vk, &mut grab);

        send_grab_key(&mut srv, grab, 400, 42, KEY_PRESSED);
        send_grab_mods(&mut srv, grab, keymap::MASK_SHIFT, 0, 0, 0);
        send_grab_key(&mut srv, grab, 410, 2, KEY_PRESSED);
        send_grab_key(&mut srv, grab, 420, 2, KEY_RELEASED);
        send_grab_key(&mut srv, grab, 430, 42, KEY_RELEASED);
        send_grab_mods(&mut srv, grab, 0, 0, 0, 0);
        pump(&mut x);

        let _ = drain_server(&mut srv, x.im, x.vk_manager, &mut vk, &mut grab);
        assert_eq!(
            x.vk_mods,
            Some((0, 0, 0, 0)),
            "Shift 松开后 vk_mods 必须回到 0"
        );
    }

    #[test]
    fn shift_letter_commits_uppercase_in_zh() {
        let (mut x, mut srv) = make_test_xime();
        let mut vk = 0u32;
        let mut grab = 0u32;
        x.global.inner.lock().unwrap().chinese = true;

        srv.send(x.im, 0, &wire::Msg::new()).unwrap();
        srv.send(x.im, 5, &wire::Msg::new()).unwrap();
        pump(&mut x);
        let _ = drain_server(&mut srv, x.im, x.vk_manager, &mut vk, &mut grab);
        send_grab_keymap(&mut srv, grab, TEST_KEYMAP);
        pump(&mut x);
        let _ = drain_server(&mut srv, x.im, x.vk_manager, &mut vk, &mut grab);

        send_grab_key(&mut srv, grab, 500, 42, KEY_PRESSED);
        send_grab_mods(&mut srv, grab, keymap::MASK_SHIFT, 0, 0, 0);
        send_grab_key(&mut srv, grab, 510, 38, KEY_PRESSED);
        send_grab_key(&mut srv, grab, 520, 38, KEY_RELEASED);
        send_grab_key(&mut srv, grab, 530, 42, KEY_RELEASED);
        send_grab_mods(&mut srv, grab, 0, 0, 0, 0);
        pump(&mut x);

        let reqs = drain_server(&mut srv, x.im, x.vk_manager, &mut vk, &mut grab);
        assert!(
            !reqs
                .iter()
                .any(|r| matches!(r, WireReq::VkKey { key: 38, .. })),
            "Shift+a 不该回注成小写 a 去组字"
        );
        assert!(
            reqs.iter()
                .any(|r| matches!(r, WireReq::Other { obj, opcode: 0 } if *obj == x.im)),
            "应当走 commit_string 把大写字母上屏"
        );
        assert!(!x.sess.engine.active(), "大写字母不该进拼音缓冲");
    }

    #[test]
    fn shift_letter_flushes_composition_in_zh() {
        let (mut x, mut srv) = make_test_xime();
        let mut vk = 0u32;
        let mut grab = 0u32;
        x.global.inner.lock().unwrap().chinese = true;

        srv.send(x.im, 0, &wire::Msg::new()).unwrap();
        srv.send(x.im, 5, &wire::Msg::new()).unwrap();
        pump(&mut x);
        let _ = drain_server(&mut srv, x.im, x.vk_manager, &mut vk, &mut grab);
        send_grab_keymap(&mut srv, grab, TEST_KEYMAP);
        pump(&mut x);
        let _ = drain_server(&mut srv, x.im, x.vk_manager, &mut vk, &mut grab);

        send_grab_key(&mut srv, grab, 600, 38, KEY_PRESSED);
        send_grab_key(&mut srv, grab, 610, 38, KEY_RELEASED);
        pump(&mut x);
        let _ = drain_server(&mut srv, x.im, x.vk_manager, &mut vk, &mut grab);
        assert!(x.sess.engine.active(), "小写字母应进组字");

        send_grab_key(&mut srv, grab, 620, 42, KEY_PRESSED);
        send_grab_mods(&mut srv, grab, keymap::MASK_SHIFT, 0, 0, 0);
        send_grab_key(&mut srv, grab, 630, 24, KEY_PRESSED);
        pump(&mut x);
        let reqs = drain_server(&mut srv, x.im, x.vk_manager, &mut vk, &mut grab);

        assert!(!x.sess.engine.active(), "上屏后拼音串要清掉");
        let commits: Vec<&WireReq> = reqs
            .iter()
            .filter(|r| matches!(r, WireReq::Other { obj, opcode: 0 } if *obj == x.im))
            .collect();
        assert_eq!(
            commits.len(),
            1,
            "组字 + 大写字母合并成一次 commit，避免顺序错乱"
        );
    }

    #[test]
    fn shift_letter_passthrough_in_en() {
        let (mut x, mut srv) = make_test_xime();
        let mut vk = 0u32;
        let mut grab = 0u32;
        x.global.inner.lock().unwrap().chinese = false;
        x.en_passthrough = true;

        srv.send(x.im, 0, &wire::Msg::new()).unwrap();
        srv.send(x.im, 5, &wire::Msg::new()).unwrap();
        pump(&mut x);
        let _ = drain_server(&mut srv, x.im, x.vk_manager, &mut vk, &mut grab);
        send_grab_keymap(&mut srv, grab, TEST_KEYMAP);
        pump(&mut x);
        let _ = drain_server(&mut srv, x.im, x.vk_manager, &mut vk, &mut grab);

        send_grab_key(&mut srv, grab, 700, 42, KEY_PRESSED);
        send_grab_mods(&mut srv, grab, keymap::MASK_SHIFT, 0, 0, 0);
        send_grab_key(&mut srv, grab, 710, 38, KEY_PRESSED);
        pump(&mut x);

        let reqs = drain_server(&mut srv, x.im, x.vk_manager, &mut vk, &mut grab);
        assert!(
            reqs.iter().any(|r| matches!(
                r,
                WireReq::VkMods { depressed, .. } if *depressed & keymap::MASK_SHIFT != 0
            )),
            "回注字母前必须先把 Shift 修饰态同步给虚拟键盘"
        );
        assert!(
            reqs.iter().any(|r| matches!(
                r,
                WireReq::VkKey {
                    key: 38,
                    state: KEY_PRESSED,
                    ..
                }
            )),
            "英文直通模式下字母要原样回注，大写交给客户端 xkb"
        );
    }

    #[test]
    fn identical_keymap_not_reuploaded_on_reactivate() {
        let (mut x, mut srv) = make_test_xime();
        let mut vk = 0u32;
        let mut grab = 0u32;

        srv.send(x.im, 0, &wire::Msg::new()).unwrap();
        srv.send(x.im, 5, &wire::Msg::new()).unwrap();
        pump(&mut x);
        let _ = drain_server(&mut srv, x.im, x.vk_manager, &mut vk, &mut grab);

        send_grab_keymap(&mut srv, grab, TEST_KEYMAP);
        send_grab_keymap(&mut srv, grab, TEST_KEYMAP);
        pump(&mut x);

        let reqs = drain_server(&mut srv, x.im, x.vk_manager, &mut vk, &mut grab);
        let km_uploads = reqs
            .iter()
            .filter(|r| matches!(r, WireReq::VkKeymap(_)))
            .count();
        assert_eq!(km_uploads, 1, "同一份 keymap 只应上传给虚拟键盘一次");
    }

    #[test]
    fn wayland_sync_config_reflects_reloaded_apps_and_style() {
        let (mut x, _srv) = make_test_xime();

        let mut settings = x.config.settings_snapshot();
        settings.layout = popup::Layout::Vertical;
        settings.cols = 4;
        settings.apps = vec![config::AppRule {
            pattern: "xime-test-nonexistent-app".into(),
            chinese: false,
        }];
        assert!(x.config.replace_for_test(settings));

        x.sync_config();

        assert_eq!(x.style.layout, popup::Layout::Vertical);
        assert_eq!(x.style.cols, 4);
        assert_eq!(
            x.app_override(Some("xime-test-nonexistent-app")),
            Some(false),
            "[apps] 规则热重载后应立即影响应用默认态"
        );
    }

    #[test]
    fn shared_global_syncs_chinese_and_variant_between_wayland_and_dbus() {
        let shared = session::Global::with_initial(true, crate::zh::Variant::Hans, false, "test");
        let wayland = shared.clone();
        let dbus = shared.clone();

        assert!(wayland.chinese());
        dbus.inner.lock().unwrap().chinese = false;
        assert!(!wayland.chinese(), "DBus 侧改中英态，Wayland 侧应立刻看到");

        let v = wayland.toggle_variant();
        assert_eq!(dbus.variant(), v, "Wayland 侧切简繁，DBus 侧应立刻看到");

        dbus.inner.lock().unwrap().chinese = true;
        assert!(wayland.chinese(), "反向同步同样成立");
    }

    #[test]
    fn wayland_toggle_does_not_trigger_dbus_popup_osd() {
        let (mut x, _srv) = make_test_xime();
        let calls = Arc::new(Mutex::new(Vec::new()));
        x.global.set_popup(Some(Arc::new(RecordingSink {
            calls: calls.clone(),
        })));
        // 走 per-app 覆盖分支，避免 toggle() 改写宿主 $XDG_RUNTIME_DIR/xime-im-state。
        x.sess.chinese_override = Some(true);

        x.toggle_language().unwrap();

        assert!(
            calls.lock().unwrap().is_empty(),
            "Wayland 只画自己的 OSD，不应调用 DBus 的 PopupSink"
        );
    }
}
