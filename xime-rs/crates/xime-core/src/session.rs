//! 三个前端共用的输入会话状态机。
//!
//! Wayland 前端、fcitx5 DBus 前端、IBus 前端共用这一份
//! 「按键 → 引擎状态迁移 → 要不要吞键 / 提交什么 / 推什么 UI」逻辑。
//! 这里不出现任何 Wayland 或 D-Bus 类型，协议层留在各自的模块里。
//!
//! 抽出来的原因：GNOME（Mutter）不实现 `zwp_input_method_v2`，xime 要靠
//! IBus 前端才能在 GNOME 上工作，而 IBus 与 fcitx5 DBus 的按键语义一致
//! （都是 X11 keysym + modifier mask），没有理由维护两套组字/选词行为。

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use crate::en;
use crate::engine::Engine;
use crate::zh::Variant;

// ---------------------------------------------------------------------------
// 常量
// ---------------------------------------------------------------------------

/// 状态栏（omarchy 的 indicator）认这两个名字：keyboard-us = 英文直通，
/// pinyin = 中文组字。
pub const IM_EN: &str = "keyboard-us";
pub const IM_ZH: &str = "pinyin";

/// 修饰键位（与 fcitx5-qt 的 flags.h、X11 modifier mask 一致）
pub const ST_SHIFT: u32 = 1 << 0;
pub const ST_CAPSLOCK: u32 = 1 << 1;
pub const ST_CTRL: u32 = 1 << 2;
#[allow(dead_code)]
pub const ST_ALT: u32 = 1 << 3;

/// X11 keysym（与 keymap 复用同一套常量，避免重复定义）
pub const KS_SPACE: u32 = 0x20;
pub use crate::keymap::{
    KS_BACKSPACE, KS_DOWN, KS_EQUAL, KS_ESCAPE, KS_MINUS, KS_PAGE_DOWN, KS_PAGE_UP, KS_RETURN,
    KS_SHIFT_L, KS_SHIFT_R, KS_UP,
};

/// 候选按页切片的 `[start, end)`。`page` 越界时收在 `total`（空切片）。
pub fn page_range(total: usize, page: usize, page_size: usize) -> (usize, usize) {
    let start = (page * page_size).min(total);
    let end = (start + page_size).min(total);
    (start, end)
}

/// keysym → 中文标点。三个前端共用同一张表，避免一个全角一个半角。
pub fn punct_of(sym: u32) -> Option<&'static str> {
    Some(match sym {
        0x2c => "，",
        0x2e => "。",
        0x3f => "？",
        0x21 => "！",
        0x3a => "：",
        0x3b => "；",
        0x28 => "（",
        0x29 => "）",
        0x5b => "【",
        0x5d => "】",
        0x3c => "《",
        0x3e => "》",
        0x2f => "、",
        0x22 => "“”",
        0x27 => "’",
        _ => return None,
    })
}

/// fcitx5 客户端自绘候选窗的 `layout` 提示：2 = 水平排列（Phase 0.5 实测微信能正确渲染）。
///
/// **不要拿它当 IBus 的 orientation 用**：fcitx 与 IBus 的枚举值不一样，
/// 混用会让 IBus 面板收到「交给系统决定」，gnome-shell 默认就是竖直一列。
pub const FCITX_LAYOUT_HORIZONTAL: i32 = 2;

/// IBus `IBusOrientation`：0 = 水平、1 = 竖直、2 = 交给系统默认。
///
/// gnome-shell 的 `ibusCandidatePopup.js` 会读这个字段（`setOrientation`），
/// 传 0 它才把候选排成一行；传 2 它走自己的默认布局，也就是竖直列表。
pub const IBUS_ORIENTATION_HORIZONTAL: i32 = 0;

/// 候选窗排版：2 = 水平排列（Phase 0.5 实测微信能正确渲染）
pub const LAYOUT_HORIZONTAL: i32 = 2;

/// 每页候选数：必须正好 9，数字键 1-9 才与之一一对应
pub const PAGE_SIZE: usize = 9;

/// 中英切换提示停留时间（毫秒）。
///
/// 900 是「看得清、又不碍事」的折中：短于 500 容易错过（尤其是快捷键切换时
/// 视线在别处），长过 1.2 s 就开始挡字。fcitx5 的默认提示也在这个量级。
pub const MODE_OSD_MS: u64 = 900;

// ---------------------------------------------------------------------------
// 全局状态
// ---------------------------------------------------------------------------

/// 自绘候选窗的后端。DBus 前端在 Wayland 会话下用 layer-shell overlay，
/// X11 会话下用 override-redirect 窗口——两者接口一致，由启动时探测决定用哪个。
pub trait PopupSink: Send + Sync {
    /// 显示一帧统一候选/提示帧（含拼音首行与分页信息）
    fn show_frame(&self, rect: (i32, i32, i32, i32), frame: &crate::popup::CandidateFrame);

    /// 旧接口默认转发：把「候选 + 选中项 + 模式」组装成最小 CandidateFrame。
    fn show(
        &self,
        rect: (i32, i32, i32, i32),
        cands: &[String],
        sel: usize,
        mode: crate::popup::Mode,
    ) {
        let frame = crate::popup::CandidateFrame {
            preedit: String::new(),
            cands: cands.to_vec(),
            selected: sel,
            page_index: 0,
            page_count: 1,
            has_prev: false,
            has_next: false,
            mode,
        };
        self.show_frame(rect, &frame);
    }

    fn hide(&self);
    /// 后端标识，写进日志与 `--status`，排查「候选窗到底由谁画」
    fn backend(&self) -> &'static str;
}

pub struct Global {
    pub inner: Mutex<GlobalInner>,
}

pub struct GlobalInner {
    pub chinese: bool,
    /// 英文态是否启用「前缀补全 + 候选窗」。
    /// 默认关闭：fcitx5 的 keyboard-us 不出候选窗，xime 也照此处理（纯透传）。
    pub en_completion: bool,
    pub variant: Variant,
    pub verbose: bool,
    /// 日志前缀，让三个前端的日志能一眼区分
    pub tag: &'static str,
    pub next_id: u32,
    /// DBus 客户端唯一名 → 它创建的 input context 路径列表。
    /// 客户端断开（唯一名被总线回收）时据此销毁它的全部 IC，避免 busctl tree 残留。
    pub contexts: HashMap<String, Vec<String>>,
    /// 自绘候选窗。仅 DBus 前端会装；Wayland 前端用 input_popup_surface，
    /// ibus 前端由面板负责。`None` 表示回退到客户端自绘（`UpdateClientSideUI`）。
    pub popup: Option<Arc<dyn PopupSink>>,
    /// 当前「拥有」候选窗的 input context id。
    ///
    /// 候选窗是**进程级唯一**的：同一时刻只能显示一个。所以必须记住是谁让它出来的，
    /// 否则任何一个上下文失焦都会把它收掉。实测踩过：Quickshell 的输入框在打字时，
    /// 终端那边恰好发来 FocusOut，候选窗当场消失，看起来像「偶发闪没」。
    pub popup_owner: Option<u32>,
    /// 切换提示的代号。每次 `flash_mode` 自增，超时那条线程只在代号没变、
    /// 且候选窗没有新归属时才收窗——否则会把随后弹出的候选条一起收掉。
    pub osd_gen: u64,
    /// 最近一次看到的光标矩形。切换提示的位置来源：按下 Shift 的那个上下文
    /// 不一定报过光标（例如状态栏点切换），此时退回「全局最近一次」。
    pub last_rect: Option<(i32, i32, i32, i32)>,
    /// 最近聚焦的输入上下文是否带 per-app 覆盖（`None`=跟随全局）。
    /// 状态栏 / 候选窗模式显示读它，保证「焦点在哪个应用就显示哪个模式」。
    pub active_override: Option<bool>,
    /// 上次读 `xime-im-state` 时看到的指纹。
    pub im_state_stamp: u64,
    /// 上次检查 `xime-im-state` 的时间（500ms 热路径节流）。
    pub im_state_checked: Option<Instant>,
}

/// 英文态的前缀补全是否开启（`XIME_EN_COMPLETION=1` 时恢复旧行为）。
///
/// 默认关闭，和命令行前端的 `--en-completion` 语义一致：fcitx5 在英文态
/// （keyboard-us）不弹候选窗、不组字，xime 也不该弹——多出来的候选窗
/// 会让人以为输入法在「抢字」，和 fcitx5 的行为对不上。
fn en_completion_enabled() -> bool {
    matches!(
        std::env::var("XIME_EN_COMPLETION").as_deref(),
        Ok("1") | Ok("true") | Ok("yes")
    )
}

impl Global {
    pub fn new(variant: Variant, verbose: bool, tag: &'static str) -> Arc<Global> {
        // 多前端共享中英状态（见 im_state 模块）：文件里有就以文件为准
        Self::with_initial(
            crate::im_state::read().unwrap_or(true),
            variant,
            verbose,
            tag,
        )
    }

    /// 不读 `im_state` 的构造入口：`--en` 启动与单测用。
    ///
    /// 单测若走 `new()` 会读到宿主真实的 `$XDG_RUNTIME_DIR/xime-im-state`，
    /// 「本机切过英文」会让测试莫名失败，因此需要这个隔离入口。
    pub fn with_initial(
        chinese: bool,
        variant: Variant,
        verbose: bool,
        tag: &'static str,
    ) -> Arc<Global> {
        Arc::new(Global {
            inner: Mutex::new(GlobalInner {
                chinese,
                en_completion: en_completion_enabled(),
                variant,
                verbose,
                tag,
                next_id: 0,
                contexts: HashMap::new(),
                popup: None,
                popup_owner: None,
                osd_gen: 0,
                last_rect: None,
                active_override: None,
                im_state_stamp: crate::im_state::stamp(),
                im_state_checked: None,
            }),
        })
    }

    /// 装上自绘候选窗（DBus 前端启动时调用一次）
    pub fn set_popup(&self, popup: Option<Arc<dyn PopupSink>>) {
        if let Ok(mut g) = self.inner.lock() {
            g.popup = popup;
        }
    }

    /// 取弹窗句柄；`None` 表示这个前端不自己画
    pub fn popup(&self) -> Option<Arc<dyn PopupSink>> {
        self.inner.lock().ok().and_then(|g| g.popup.clone())
    }

    /// 当前候选窗归谁（`None` = 没显示）
    pub fn popup_owner(&self) -> Option<u32> {
        self.inner.lock().ok().and_then(|g| g.popup_owner)
    }

    /// 声明「这次候选窗是我让它出来的」。后续只有这个上下文能收窗。
    pub fn popup_claim(&self, ic: u32) {
        if let Ok(mut g) = self.inner.lock() {
            g.popup_owner = Some(ic);
            // 候选窗接管了屏幕：作废还在路上的提示收回，
            // 否则 900 ms 后那条线程会把刚弹出来的候选条收掉
            g.osd_gen += 1;
        }
    }

    /// 记住最近一次光标矩形（DBus 前端在 `SetCursorRect` 时调用）。
    pub fn remember_rect(&self, rect: Option<(i32, i32, i32, i32)>) {
        if let Ok(mut g) = self.inner.lock() {
            g.last_rect = rect;
        }
    }

    /// 中英切换时弹一个「EN」「中」的小提示，`MODE_OSD_MS` 后自动收回。
    ///
    /// 不登记 `popup_owner`：它不属于任何输入上下文，任何 IC 失焦都不该收它
    /// （那正是「候选窗偶发闪没」的老毛病）。取而代之的是用 `osd_gen` 自我作废，
    /// 一旦候选窗真的接管（`popup_claim`），提示的收回就自动让位。
    pub fn flash_mode(self: &Arc<Self>, rect: Option<(i32, i32, i32, i32)>) {
        self.flash_mode_for(rect, MODE_OSD_MS);
    }

    /// `ms` 只为测试留口子；生产路径一律用 `MODE_OSD_MS`。
    fn flash_mode_for(self: &Arc<Self>, rect: Option<(i32, i32, i32, i32)>, ms: u64) {
        let (sink, label, gen, rect) = {
            let mut g = match self.inner.lock() {
                Ok(g) => g,
                Err(_) => return,
            };
            // 没有光标位置就不弹：layer 后端会把提示按 (0,0) 丢到屏幕左上角，
            // 比不弹更让人困惑。优先用调用方的，其次用全局最近一次的。
            let Some(rect) = rect.or(g.last_rect) else {
                return;
            };
            let Some(sink) = g.popup.clone() else { return };
            g.osd_gen += 1;
            let label = if g.active_override.unwrap_or(g.chinese) {
                "中"
            } else {
                "EN"
            };
            (sink, label.to_string(), g.osd_gen, rect)
        };

        sink.show(
            rect,
            std::slice::from_ref(&label),
            0,
            crate::popup::Mode::Osd,
        );

        let me = Arc::clone(self);
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(ms));
            let sink = {
                let g = match me.inner.lock() {
                    Ok(g) => g,
                    Err(_) => return,
                };
                // 期间又切了一次（代号变了）或候选窗接管了（有 owner）：不收回
                if g.osd_gen != gen || g.popup_owner.is_some() {
                    return;
                }
                g.popup.clone()
            };
            if let Some(sink) = sink {
                sink.hide();
            }
        });
    }

    /// 收窗——仅当候选窗属于 `ic` 时才真的收。
    ///
    /// 这是「候选窗偶发闪没」的修法：多个输入上下文同时存在时，任一失焦都收窗
    /// 会把别人正在显示的候选条一起抹掉。锁在收窗之前释放，避免与 `popup()`
    /// 里的加锁互相等待。
    pub fn popup_hide_if_owner(&self, ic: u32) {
        let sink = {
            let mut g = match self.inner.lock() {
                Ok(g) => g,
                Err(_) => return,
            };
            if g.popup_owner != Some(ic) {
                return;
            }
            g.popup_owner = None;
            g.popup.clone()
        };
        if let Some(p) = sink {
            p.hide();
        }
    }

    /// 丢弃某个上下文的候选窗归属（DestroyIC 时用），顺带收窗
    pub fn popup_forget(&self, ic: u32) {
        self.popup_hide_if_owner(ic);
    }

    pub fn log(&self, msg: &str) {
        let (on, tag) = match self.inner.lock() {
            Ok(g) => (g.verbose, g.tag),
            Err(_) => (false, "xime"),
        };
        if on {
            eprintln!("{tag}: {msg}");
        }
    }

    pub fn chinese(&self) -> bool {
        self.inner.lock().map(|g| g.chinese).unwrap_or(true)
    }

    /// 当前「对外显示」的中英状态：焦点上下文若有 per-app 覆盖就用它，否则用全局。
    /// 状态栏、切换提示都读这个，而不是裸的 `chinese()`。
    pub fn active_chinese(&self) -> bool {
        self.inner
            .lock()
            .map(|g| g.active_override.unwrap_or(g.chinese))
            .unwrap_or(true)
    }

    /// 记录最近聚焦上下文是否带 per-app 覆盖。`focus_in` / 建上下文时调用。
    pub fn set_active_override(&self, v: Option<bool>) {
        if let Ok(mut g) = self.inner.lock() {
            g.active_override = v;
        }
    }

    pub fn en_completion(&self) -> bool {
        self.inner.lock().map(|g| g.en_completion).unwrap_or(false)
    }

    pub fn variant(&self) -> Variant {
        self.inner
            .lock()
            .map(|g| g.variant)
            .unwrap_or(Variant::Hans)
    }

    /// 简繁切换（Ctrl+Shift+F），返回切换后的形态，调用方据此就地重算
    pub fn toggle_variant(&self) -> Variant {
        let mut g = match self.inner.lock() {
            Ok(g) => g,
            Err(_) => return Variant::Hans,
        };
        g.variant = g.variant.toggled();
        let v = g.variant;
        if g.verbose {
            let tag = g.tag;
            eprintln!("{tag}: 输出形态切换为{}", v.label());
        }
        v
    }

    /// 按输入法名设置中英状态，供状态栏 / 外部工具调用
    pub fn set_im(&self, name: &str) -> bool {
        let zh = match name {
            IM_ZH => true,
            IM_EN => false,
            _ => return false,
        };
        let (verbose, tag) = {
            let mut g = match self.inner.lock() {
                Ok(g) => g,
                Err(_) => return false,
            };
            g.chinese = zh;
            // 显式设全局态时清掉活跃覆盖，否则状态栏/外部工具点了会「看起来没反应」
            // （显示仍走 per-app 覆盖值）。下次 focus_in 会重新登记覆盖。
            g.active_override = None;
            (g.verbose, g.tag)
        };
        // 锁内只做纯内存计算：写文件放在锁外，避免阻塞另一前端按键。
        crate::im_state::write(zh);
        // 自己刚写完，刷新指纹，避免下一次 sync_shared_changed 误判为外部变更。
        if let Ok(mut g) = self.inner.lock() {
            g.im_state_stamp = crate::im_state::stamp();
        }
        if verbose {
            eprintln!("{tag}: 切到 {name}（{}）", if zh { "中文" } else { "英文" });
        }
        true
    }

    pub fn im_name(&self) -> &'static str {
        if self.active_chinese() {
            IM_ZH
        } else {
            IM_EN
        }
    }

    pub fn toggle(&self) -> bool {
        let (now, verbose, tag) = {
            let mut g = match self.inner.lock() {
                Ok(g) => g,
                Err(_) => return true,
            };
            g.chinese = !g.chinese;
            (g.chinese, g.verbose, g.tag)
        };
        // 同步给其它前端，避免各自漂移。写文件放在锁外。
        crate::im_state::write(now);
        if let Ok(mut g) = self.inner.lock() {
            g.im_state_stamp = crate::im_state::stamp();
        }
        if verbose {
            eprintln!("{tag}: 切换为{}", if now { "中文" } else { "英文" });
        }
        now
    }

    pub fn alloc_id(&self) -> u32 {
        let mut g = match self.inner.lock() {
            Ok(g) => g,
            Err(_) => return 1,
        };
        g.next_id += 1;
        g.next_id
    }

    /// 把其它前端刚改过的中英状态同步过来。
    ///
    /// 几个进程分别服务不同应用：在终端（Wayland）里按 Shift 切英文，Qt / GNOME
    /// 这边必须跟着变，否则用户会遇到「同一个键在两边表现不同」且毫无提示。
    pub fn sync_shared(&self) {
        let _ = self.sync_shared_changed();
    }

    /// 与 `sync_shared` 相同，但把「是否真的发生了变化」返回给调用方。
    ///
    /// `--both` 同进程下 Wayland 前端需要这个返回值来决定是否清空组字状态。
    pub fn sync_shared_changed(&self) -> Option<bool> {
        // 500ms 节流：按键热路径不再每次都 open+read，最多两秒一次也不影响手感。
        {
            let mut g = match self.inner.lock() {
                Ok(g) => g,
                Err(_) => return None,
            };
            let now = Instant::now();
            if let Some(last) = g.im_state_checked {
                if now.duration_since(last).as_millis() < 500 {
                    return None;
                }
            }
            g.im_state_checked = Some(now);
        }

        // stat 在锁外；指纹没变就不读文件。
        let stamp = crate::im_state::stamp();
        {
            let mut g = match self.inner.lock() {
                Ok(g) => g,
                Err(_) => return None,
            };
            if g.im_state_stamp == stamp {
                return None;
            }
            g.im_state_stamp = stamp;
        }

        let zh = crate::im_state::read()?;
        let (verbose, tag) = {
            let mut g = match self.inner.lock() {
                Ok(g) => g,
                Err(_) => return None,
            };
            if g.chinese == zh {
                return None;
            }
            g.chinese = zh;
            (g.verbose, g.tag)
        };
        if verbose {
            eprintln!(
                "{tag}: 同步为{}（另一前端切换）",
                if zh { "中文" } else { "英文" }
            );
        }
        Some(zh)
    }

    /// 记录某个客户端（owner 唯一名）名下新注册的 input context 路径。
    pub fn register_context(&self, owner: String, path: String) {
        if let Ok(mut g) = self.inner.lock() {
            g.contexts.entry(owner).or_default().push(path);
        }
    }

    /// 取走某个客户端名下的全部 IC 路径（并清空该条目），用于断开时回收。
    pub fn take_contexts(&self, owner: &str) -> Vec<String> {
        self.inner
            .lock()
            .map(|mut g| g.contexts.remove(owner).unwrap_or_default())
            .unwrap_or_default()
    }

    /// 从所有客户端的清单里摘掉一个已销毁的 IC 路径。
    ///
    /// 客户端自己发 DestroyIC 时用：路径要立刻从清单里移除，否则它断开连接时
    /// 还会对这个已不存在的对象再 remove 一次，日志里出现一串无害但误导的报错。
    pub fn forget_context(&self, path: &str) {
        if let Ok(mut g) = self.inner.lock() {
            for v in g.contexts.values_mut() {
                v.retain(|p| p != path);
            }
            g.contexts.retain(|_, v| !v.is_empty());
        }
    }
}

// ---------------------------------------------------------------------------
// 一次按键的产物
// ---------------------------------------------------------------------------

/// 一次按键处理后需要对外做的事，全部在锁外执行（信号发送是 async）
pub struct Outcome {
    pub consumed: bool,
    pub commit: Option<String>,
    /// Some 表示要推送一次 UI（组字串 / 候选）
    pub ui: Option<Snapshot>,
}

pub struct Snapshot {
    pub preedit: String,
    /// 当前页的候选（最多 PAGE_SIZE 条）
    pub cands: Vec<String>,
    pub sel: usize,
    pub has_prev: bool,
    pub has_next: bool,
    /// 当前页码（从 0 开始）
    pub page: usize,
    /// 总页数（至少 1）
    pub page_count: usize,
}

impl Snapshot {
    pub fn empty() -> Snapshot {
        Snapshot {
            preedit: String::new(),
            cands: Vec::new(),
            sel: 0,
            has_prev: false,
            has_next: false,
            page: 0,
            page_count: 1,
        }
    }
}

impl Outcome {
    pub fn ignore() -> Outcome {
        Outcome {
            consumed: false,
            commit: None,
            ui: None,
        }
    }
}

// ---------------------------------------------------------------------------
// 会话内部状态
// ---------------------------------------------------------------------------

pub struct CtxInner {
    /// 中文：拼音解码
    pub engine: Engine,
    /// 英文：前缀补全（中文模式下始终为空，切换时两边一起清）
    pub en: en::EnEngine,
    /// 候选页码。中文候选最多 128 条，一屏只放 9 条，需翻页
    pub page: usize,
    pub focused: bool,
    /// 当前焦点是密码框：全键透传
    pub sensitive: bool,
    /// Shift 按下但未松开：松开时决定是切换中英还是输入大写
    pub shift_pending: bool,
    /// 上一次「按下」是否被消费。松开事件跟着它走，避免「按下吞了、松开没吞」
    /// 导致客户端把字符又插进缓冲区。
    pub last_consumed: bool,
    /// 客户端最近一次 `SetCursorRect` 给的光标矩形（根窗口坐标）。
    /// X11 自绘候选窗靠它定位；`None` 表示客户端还没报过，此时只能回退客户端自绘。
    pub cursor: Option<(i32, i32, i32, i32)>,
    /// 本上下文的中英状态覆盖。`None` = 跟随全局（Wayland / IBus 前端都是如此）。
    /// `Some(_)` = 该应用有自己的默认输入法（fcitx DBus 前端按 program 解析出来）。
    pub chinese_override: Option<bool>,
    /// 本上下文对应的应用名（fcitx 的 program 字段），用于切换时记住状态。
    pub program: Option<String>,
}

impl CtxInner {
    pub fn new(variant: Variant) -> CtxInner {
        let mut engine = Engine::new();
        engine.set_variant(variant);
        CtxInner {
            engine,
            en: en::EnEngine::new(),
            page: 0,
            focused: false,
            sensitive: false,
            shift_pending: false,
            last_consumed: false,
            cursor: None,
            chinese_override: None,
            program: None,
        }
    }

    /// 两个引擎互斥，切换中英 / 放弃组字时一起清，避免残留串串味
    pub fn reset_all(&mut self) {
        self.engine.reset();
        self.en.reset();
        self.page = 0;
    }
}

// ---------------------------------------------------------------------------
// 按键处理
// ---------------------------------------------------------------------------

/// 中文模式的按键处理：组字、候选、翻页（DBus / IBus 使用默认每页 9 条、回车上屏首选）
pub fn key_zh(st: &mut CtxInner, keyval: u32) -> Outcome {
    key_zh_with(st, keyval, PAGE_SIZE, false)
}

/// 中文模式的可参数化按键处理，供三前端共用：
/// - `page_size`：每页候选数（DBus/IBus 固定 9；Wayland 按候选窗形态 6 或 9）
/// - `enter_raw`：回车是否上屏原始拼音（Wayland 沿用回车提交原拼音的习惯；DBus/IBus 回车提交首选）
pub fn key_zh_with(st: &mut CtxInner, keyval: u32, page_size: usize, enter_raw: bool) -> Outcome {
    let composing = st.engine.active();

    if composing {
        match keyval {
            // 空格：提交当前页首候选
            KS_SPACE => {
                let text = pick_engine(&st.engine, st.page * page_size)
                    .unwrap_or_else(|| st.engine.input.clone());
                st.engine.reset();
                st.page = 0;
                return Outcome {
                    consumed: true,
                    commit: Some(text),
                    ui: Some(Snapshot::empty()),
                };
            }
            // 回车：按前端约定提交原始拼音或当前页首候选
            KS_RETURN => {
                let text = if enter_raw {
                    raw_commit_engine(&st.engine)
                } else {
                    pick_engine(&st.engine, st.page * page_size)
                        .unwrap_or_else(|| st.engine.input.clone())
                };
                st.engine.reset();
                st.page = 0;
                return Outcome {
                    consumed: true,
                    commit: Some(text),
                    ui: Some(Snapshot::empty()),
                };
            }
            // Esc：放弃这次组字
            KS_ESCAPE => {
                st.engine.reset();
                st.page = 0;
                return Outcome {
                    consumed: true,
                    commit: None,
                    ui: Some(Snapshot::empty()),
                };
            }
            KS_BACKSPACE => {
                st.engine.backspace();
                st.page = 0;
                return Outcome {
                    consumed: true,
                    commit: None,
                    ui: Some(snapshot_with(st, page_size)),
                };
            }
            // 翻页：到边界就吞键不动作（与 fcitx5 一致，不会把 - 漏给应用）
            KS_MINUS | KS_PAGE_UP | KS_UP => {
                st.page = st.page.saturating_sub(1);
                return Outcome {
                    consumed: true,
                    commit: None,
                    ui: Some(snapshot_with(st, page_size)),
                };
            }
            KS_EQUAL | KS_PAGE_DOWN | KS_DOWN => {
                if (st.page + 1) * page_size < st.engine.cands.len() {
                    st.page += 1;
                }
                return Outcome {
                    consumed: true,
                    commit: None,
                    ui: Some(snapshot_with(st, page_size)),
                };
            }
            // 数字 1-9 选词：序号按当前页算，不是全局序号
            0x31..=0x39 => {
                let in_page = (keyval - 0x31) as usize;
                let idx = st.page * page_size + in_page;
                if in_page < page_size {
                    if let Some(w) = pick_engine(&st.engine, idx) {
                        st.engine.reset();
                        st.page = 0;
                        return Outcome {
                            consumed: true,
                            commit: Some(w),
                            ui: Some(Snapshot::empty()),
                        };
                    }
                }
                // 超出候选范围：不吞键
                return Outcome::ignore();
            }
            _ => {}
        }
    }

    // 字母：进入或延续组字
    if let Some(c) = ascii_letter(keyval) {
        st.engine.push_char(c.to_ascii_lowercase());
        st.page = 0;
        return Outcome {
            consumed: true,
            commit: None,
            ui: Some(snapshot_with(st, page_size)),
        };
    }

    // 中文标点：三个前端共用同一张映射表，组字中先把候选上屏。
    // 注意 `-` / `=` / PageUp / PageDown 在上面已作为翻页键处理掉了，
    // 这里不会被误判成标点。
    if let Some(p) = punct_of(keyval) {
        let cand = if composing {
            pick_engine(&st.engine, st.page * page_size).unwrap_or_else(|| st.engine.input.clone())
        } else {
            String::new()
        };
        st.engine.reset();
        st.page = 0;
        return Outcome {
            consumed: true,
            commit: Some(format!("{cand}{p}")),
            ui: Some(Snapshot::empty()),
        };
    }

    // 其它键：不组字时透传，交给应用自己处理
    Outcome::ignore()
}

/// 英文模式的按键处理：前缀补全 + 候选窗，与中文共用同一套 UI 流程
pub fn key_en(st: &mut CtxInner, keyval: u32, state: u32) -> Outcome {
    key_en_with(st, keyval, state, PAGE_SIZE)
}

pub fn key_en_with(st: &mut CtxInner, keyval: u32, state: u32, cap: usize) -> Outcome {
    if st.en.active() {
        match keyval {
            // 空格确认补全，但空格本身不吞——「hel␣」应得到「hello␣」
            KS_SPACE => {
                let text = st.en.cands.first().cloned().unwrap_or_else(|| st.en.raw());
                st.en.reset();
                st.page = 0;
                return Outcome {
                    consumed: false,
                    commit: Some(text),
                    ui: Some(Snapshot::empty()),
                };
            }
            // 回车上屏「我刚敲的字母」，回车本身也交给应用
            KS_RETURN => {
                let text = st.en.raw();
                st.en.reset();
                st.page = 0;
                return Outcome {
                    consumed: false,
                    commit: Some(text),
                    ui: Some(Snapshot::empty()),
                };
            }
            KS_ESCAPE => {
                st.en.reset();
                st.page = 0;
                return Outcome {
                    consumed: true,
                    commit: None,
                    ui: Some(Snapshot::empty()),
                };
            }
            KS_BACKSPACE => {
                st.en.backspace(cap);
                return Outcome {
                    consumed: true,
                    commit: None,
                    ui: Some(snapshot_with(st, cap)),
                };
            }
            0x31..=0x39 => {
                let idx = (keyval - 0x31) as usize;
                if idx < cap {
                    let key = st.en.raw();
                    if let Some(w) = pick_for(&key, idx, &st.en.cands) {
                        st.en.reset();
                        st.page = 0;
                        return Outcome {
                            consumed: true,
                            commit: Some(w),
                            ui: Some(Snapshot::empty()),
                        };
                    }
                }
                return Outcome::ignore();
            }
            _ => {}
        }
    }

    if let Some(c) = char::from_u32(keyval).filter(|c| c.is_ascii_alphabetic()) {
        st.en.set_caps((state & ST_CAPSLOCK) != 0);
        st.en.push_char(c, cap);
        st.page = 0;
        return Outcome {
            consumed: true,
            commit: None,
            ui: Some(snapshot_with(st, cap)),
        };
    }

    Outcome::ignore()
}

/// 提交当前组字的首选候选（中英切换、自检等场景）；经 `pick` 记录上屏历史。
pub fn commit_current(st: &mut CtxInner, chinese: bool, page_size: usize) -> Option<String> {
    let text = if !chinese {
        if let Some(s) = st.en.cands.first().cloned() {
            Some(s)
        } else if st.en.active() {
            Some(st.en.raw())
        } else {
            None
        }
    } else if let Some(s) = pick_engine(&st.engine, st.page * page_size) {
        Some(s)
    } else if st.engine.active() {
        Some(st.engine.input.clone())
    } else {
        None
    };
    if text.is_some() {
        st.reset_all();
    }
    text
}

pub fn pick(idx: usize, cands: &[String]) -> Option<String> {
    pick_for("", idx, cands)
}

/// 带拼音上下文的选词：所有上屏路径都收敛在这里，写一条学习日志。
/// 放在这里而不是各调用点：漏一个调用点就是「某些词永远学不到」。
pub fn pick_for(key: &str, idx: usize, cands: &[String]) -> Option<String> {
    let w = cands.get(idx)?.clone();
    crate::learning::record_pick(key, &w);
    Some(w)
}

fn typo_feedback_for<'a>(
    input: &'a str,
    tag: crate::fuzzy::TypoTag,
    accept: bool,
) -> Option<crate::learning::TypoFeedback<'a>> {
    let typed = input.get(tag.typed_start as usize..tag.typed_end as usize)?;
    let intended = crate::fuzzy::syllable_str(tag.intended_idx)?;
    if !crate::fuzzy::is_valid_typo_pair(tag.kind, typed, intended) {
        return None;
    }
    if accept {
        // 单音节模糊音不学习，避免把单字首选带偏。
        if crate::fuzzy::is_single_syllable_input(input) {
            return None;
        }
        Some(crate::learning::TypoFeedback::Accept {
            kind: tag.kind,
            typed,
            intended,
        })
    } else {
        Some(crate::learning::TypoFeedback::Reject {
            kind: tag.kind,
            typed,
            intended,
        })
    }
}

/// 中文引擎统一选词入口：合并记录 `P`（选中纠错词时用修复后的规范拼音）
/// 与可选 `Y`（确认错拼）/`N`（拒绝首位纠错）。
pub fn pick_engine(engine: &Engine, idx: usize) -> Option<String> {
    let w = engine.cands.get(idx)?.clone();
    if let Some(tag) = engine.origin(idx) {
        let key = engine.repaired_key(idx);
        let feedback = typo_feedback_for(&engine.input, tag, true);
        crate::learning::record_pick_with_typo(key.as_ref(), &w, feedback);
    } else if idx > 0 {
        let feedback = engine
            .origin(0)
            .and_then(|top| typo_feedback_for(&engine.input, top, false));
        crate::learning::record_pick_with_typo(&engine.input, &w, feedback);
    } else {
        crate::learning::record_pick(&engine.input, &w);
    }
    Some(w)
}

/// 原样提交输入串（Wayland 回车）：存在纠错候选或该串已被抑制时记一次 `S`。
///
/// 已抑制的串不会再有纠错候选（`has_typo_candidate() == false`），但用户再次原样
/// 提交仍是在表达「不要纠这个串」，要累计进抑制次数才能达到 ≥2 次的长期抑制。
pub fn raw_commit_engine(engine: &Engine) -> String {
    if engine.has_typo_candidate() || crate::learning::is_typo_suppressed(&engine.input) {
        crate::learning::record_typo_suppress(&engine.input);
    }
    engine.input.clone()
}

/// 取一次 UI 快照。中文按页切片，英文本来就只够一页。
pub fn snapshot(st: &CtxInner) -> Snapshot {
    snapshot_with(st, PAGE_SIZE)
}

pub fn snapshot_with(st: &CtxInner, page_size: usize) -> Snapshot {
    let page_size = page_size.max(1);
    if st.engine.active() {
        let total = st.engine.cands.len();
        let (start, end) = page_range(total, st.page, page_size);
        let page_count = total.div_ceil(page_size).max(1);
        // 拼音优先取引擎的 preedit（异常情况下为空则回退 input）
        let preedit = if !st.engine.preedit.is_empty() {
            st.engine.preedit.clone()
        } else {
            st.engine.input.clone()
        };
        return Snapshot {
            preedit,
            cands: st.engine.cands[start..end].to_vec(),
            sel: 0,
            has_prev: st.page > 0,
            has_next: end < total,
            page: st.page,
            page_count,
        };
    }
    if st.en.active() {
        let total = st.en.cands.len();
        let page_count = total.div_ceil(page_size).max(1);
        return Snapshot {
            preedit: st.en.preedit().to_string(),
            cands: st.en.cands.clone(),
            sel: 0,
            has_prev: false,
            has_next: false,
            page: 0,
            page_count,
        };
    }
    Snapshot::empty()
}

pub fn ascii_letter(keyval: u32) -> Option<char> {
    let c = char::from_u32(keyval)?;
    if c.is_ascii_alphabetic() {
        Some(c)
    } else {
        None
    }
}

/// Shift + 字母：上屏大写字母，**不**喂给拼音引擎。
///
/// fcitx5 的拼音会把 Shift+字母 当小写拼音吞掉（`pinyin.cpp` 里 `isUAZ()` 与
/// `isLAZ()` 同分支，先 `filterAndAccept()` 再 `context_.type()`；libime 只在
/// 大写上打「不可再拼」的音节标记），用户体感就是「中文模式打不出大写」。
/// 搜狗、微软拼音都是直接上屏大写，这里跟随后者。
///
/// 组字中先按标点的同一约定上屏首候选：大写字母夹在 preedit 中间时，
/// 落点和顺序取决于客户端，不可控。
fn commit_upper(st: &mut CtxInner, c: char) -> Outcome {
    commit_upper_with(st, c, PAGE_SIZE)
}

pub fn commit_upper_with(st: &mut CtxInner, c: char, page_size: usize) -> Outcome {
    let head = if st.engine.active() {
        pick_engine(&st.engine, st.page * page_size).unwrap_or_else(|| st.engine.input.clone())
    } else {
        String::new()
    };
    st.reset_all();
    st.last_consumed = true;
    Outcome {
        consumed: true,
        commit: Some(format!("{head}{}", c.to_ascii_uppercase())),
        ui: Some(Snapshot::empty()),
    }
}

/// Shift 单击判定：按下时只记 `shift_pending`，松开且中间没敲别的键才算单击。
///
/// 三个前端以前各写一份，IBus 那份漏了——GNOME 下（Mutter 不实现
/// `zwp_input_method_v2`，只能走 IBus）按 Shift 永远停在中文，用户只能靠
/// Ctrl+Space。判定收在这里，前端只剩「切换后把残串送出去」这一步。
pub fn shift_click(st: &mut CtxInner, keyval: u32, release: bool) -> bool {
    if !release || (keyval != KS_SHIFT_L && keyval != KS_SHIFT_R) {
        return false;
    }
    let clicked = st.shift_pending;
    st.shift_pending = false;
    clicked
}

/// 切换中英要带出去的东西：残留组字串 + 光标矩形。
///
/// 光标矩形是给 `flash_mode` 用的——它要拿 Global 的锁，调用方得在释放
/// 上下文锁之后再弹提示，所以只能连同残串一起返回。
pub type ToggleResult = (Option<String>, Option<(i32, i32, i32, i32)>);

/// 切换中英，并把切换前的残留组字串交出来——按 Shift 不该把已敲的拼音丢掉。
pub fn toggle_keep_leftover(global: &Arc<Global>, st: &mut CtxInner) -> ToggleResult {
    // 走 toggle_mode 而非 global.toggle()：带 per-app 覆盖时只翻本地，
    // 与 Ctrl+Space 的路径一致（远端新架构）。
    toggle_mode(global, st);
    let leftover = if st.engine.active() {
        st.engine.input.clone()
    } else if st.en.active() {
        st.en.raw()
    } else {
        String::new()
    };
    let cursor = st.cursor;
    st.reset_all();
    if leftover.is_empty() {
        (None, cursor)
    } else {
        (Some(leftover), cursor)
    }
}

// ---------------------------------------------------------------------------
// 一次按键的完整决策
// ---------------------------------------------------------------------------

/// 本上下文的有效中英状态：有 per-app 覆盖用它，否则跟随全局。
pub fn eff_chinese(global: &Global, st: &CtxInner) -> bool {
    st.chinese_override.unwrap_or_else(|| global.chinese())
}

/// 在当前上下文里切换中英。
///
/// - 带 per-app 覆盖（DBus 前端识别到 program 且配了规则）：只翻本地值并记忆到
///   `app_mode`，全局状态不动——这样别的应用不受影响。
/// - 无覆盖（Wayland / IBus，或没配规则的应用）：和以前一样翻全局，并同步给其它前端。
///
/// 返回切换后的状态；`flash_mode` 会读 `active_override` 显示正确标签。
pub fn toggle_mode(global: &Arc<Global>, st: &mut CtxInner) -> bool {
    if let Some(cur) = st.chinese_override {
        let now = !cur;
        st.chinese_override = Some(now);
        if let Some(p) = &st.program {
            crate::app_mode::set(p, now);
        }
        global.set_active_override(Some(now));
        let prog = st.program.clone().unwrap_or_default();
        global.log(&format!(
            "{prog}: 切到{}（按应用记忆）",
            if now { "中文" } else { "英文" }
        ));
        now
    } else {
        let now = global.toggle();
        global.set_active_override(None);
        now
    }
}

/// 按键进来后的全部判断：松开跟随、密码框透传、Ctrl 组合、Shift 记账、
/// 中英分派。三个前端共用同一份，保证「同一个键在哪儿都一个表现」。
pub fn handle_key(
    global: &Arc<Global>,
    st: &mut CtxInner,
    keyval: u32,
    state: u32,
    release: bool,
) -> Outcome {
    // 松开事件：跟随上一次按下的消费结果
    if release {
        return Outcome {
            consumed: st.last_consumed,
            commit: None,
            ui: None,
        };
    }

    // 密码框 / PIN：任何字符都不拦，交回应用自己处理
    if st.sensitive {
        st.last_consumed = false;
        return Outcome::ignore();
    }

    let ctrl = (state & ST_CTRL) != 0;
    let shift = (state & ST_SHIFT) != 0;

    // Ctrl+Space 切换中英（先于其它判断，避免空格被当成上屏）
    if ctrl && keyval == KS_SPACE {
        st.shift_pending = false;
        st.reset_all();
        toggle_mode(global, st);
        global.flash_mode(st.cursor);
        st.last_consumed = true;
        return Outcome {
            consumed: true,
            commit: None,
            ui: Some(Snapshot::empty()),
        };
    }

    // Ctrl+Shift+F 简繁切换（与 fcitx5 一致）
    if ctrl && shift && (keyval == 'f' as u32 || keyval == 'F' as u32) {
        let v = global.toggle_variant();
        st.engine.set_variant(v);
        st.page = 0;
        st.shift_pending = false;
        st.last_consumed = true;
        let snap = snapshot(st);
        return Outcome {
            consumed: true,
            commit: None,
            ui: Some(snap),
        };
    }

    // 其它 Ctrl 组合一律透传：否则 Ctrl+C / Ctrl+V 会被当成字母吃掉
    if ctrl {
        st.shift_pending = false;
        st.last_consumed = false;
        return Outcome::ignore();
    }

    // Shift 单击切换中英：这里只记账，松开时再决定
    if keyval == KS_SHIFT_L || keyval == KS_SHIFT_R {
        st.shift_pending = true;
        st.last_consumed = false;
        return Outcome::ignore();
    }
    st.shift_pending = false;

    // 本上下文的有效中英状态（per-app 覆盖优先，否则全局）
    let chinese = eff_chinese(global, st);

    // 英文直通：与 fcitx5 的 keyboard-us 完全一致——不组字、不推 preedit、
    // 不出候选窗，按键原样交回客户端。前缀补全只在 XIME_EN_COMPLETION=1 时启用。
    if !chinese && !global.en_completion() {
        if st.en.active() {
            st.reset_all();
        }
        st.last_consumed = false;
        return Outcome::ignore();
    }

    let out = if chinese {
        // Shift + 字母：上屏大写字母，不进拼音缓冲。
        // 只认「Shift 真按着」——Caps Lock 造成的大写仍按拼音处理，
        // 否则开了大写锁定就没法打中文。
        if shift {
            if let Some(c) = ascii_letter(keyval) {
                return commit_upper(st, c);
            }
        }
        key_zh(st, keyval)
    } else {
        key_en(st, keyval, state)
    };
    st.last_consumed = out.consumed;
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// 只记「被收了几次」的假候选窗，用来验证归属逻辑
    struct FakeSink(AtomicUsize);

    impl PopupSink for FakeSink {
        fn show_frame(&self, _r: (i32, i32, i32, i32), _f: &crate::popup::CandidateFrame) {}
        fn hide(&self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
        fn backend(&self) -> &'static str {
            "fake"
        }
    }

    /// 多个输入上下文共用同一个候选窗：只有「出窗的那个」失焦才允许收窗。
    /// 不这样做时，任一旁路上下文 FocusOut 都会把别人正在看的候选条抹掉。
    #[test]
    fn only_owner_can_hide_popup() {
        let g = Global::new(Variant::Hans, false, "test");
        let sink = Arc::new(FakeSink(AtomicUsize::new(0)));
        g.set_popup(Some(sink.clone()));

        // ic1 出窗 → 归属 ic1
        g.popup_claim(1);
        assert_eq!(g.popup_owner(), Some(1));

        // ic2 失焦：不该收
        g.popup_hide_if_owner(2);
        assert_eq!(sink.0.load(Ordering::SeqCst), 0, "非归属者的失焦不能收窗");
        assert_eq!(g.popup_owner(), Some(1), "归属不应被旁路清掉");

        // ic1 自己收：收一次，归属清空
        g.popup_hide_if_owner(1);
        assert_eq!(sink.0.load(Ordering::SeqCst), 1);
        assert_eq!(g.popup_owner(), None);

        // 重复收窗不应再发一次（避免无谓的 surface 提交）
        g.popup_hide_if_owner(1);
        assert_eq!(sink.0.load(Ordering::SeqCst), 1);
    }

    /// DestroyIC 之后归属要清掉，否则同一个 id 复用（不会复用，但语义要对）
    /// 或残留记录都会挡住新上下文的收窗路径。
    #[test]
    fn forget_releases_ownership() {
        let g = Global::new(Variant::Hans, false, "test");
        let sink = Arc::new(FakeSink(AtomicUsize::new(0)));
        g.set_popup(Some(sink.clone()));
        g.popup_claim(7);
        g.popup_forget(7);
        assert_eq!(g.popup_owner(), None);
        assert_eq!(sink.0.load(Ordering::SeqCst), 1);
    }

    /// 记录调用内容的假后端：用来断言「弹的是提示、不是候选」。
    #[derive(Default)]
    struct RecSink {
        shows: AtomicUsize,
        osd_shows: AtomicUsize,
        hides: AtomicUsize,
    }

    impl PopupSink for RecSink {
        fn show_frame(&self, _r: (i32, i32, i32, i32), f: &crate::popup::CandidateFrame) {
            self.shows.fetch_add(1, Ordering::SeqCst);
            if f.mode == crate::popup::Mode::Osd {
                self.osd_shows.fetch_add(1, Ordering::SeqCst);
            }
        }
        fn hide(&self) {
            self.hides.fetch_add(1, Ordering::SeqCst);
        }
        fn backend(&self) -> &'static str {
            "rec"
        }
    }

    /// 没有光标位置就不该弹：layer 后端会把它丢到屏幕左上角，比不弹更困惑。
    #[test]
    fn no_rect_no_osd() {
        let g = Global::new(Variant::Hans, false, "test");
        let sink = Arc::new(RecSink::default());
        g.set_popup(Some(sink.clone()));
        g.flash_mode_for(None, 5);
        std::thread::sleep(std::time::Duration::from_millis(30));
        assert_eq!(sink.shows.load(Ordering::SeqCst), 0);
        assert_eq!(sink.hides.load(Ordering::SeqCst), 0);
    }

    /// 提示弹出后到点自动收回，且弹的是 Osd 形态（不是候选条）。
    #[test]
    fn osd_shows_then_hides() {
        let g = Global::new(Variant::Hans, false, "test");
        let sink = Arc::new(RecSink::default());
        g.set_popup(Some(sink.clone()));
        g.flash_mode_for(Some((10, 20, 2, 20)), 10);
        assert_eq!(
            sink.osd_shows.load(Ordering::SeqCst),
            1,
            "应当以 Osd 形态出窗"
        );
        std::thread::sleep(std::time::Duration::from_millis(80));
        assert_eq!(sink.hides.load(Ordering::SeqCst), 1, "到期应当收回");
    }

    /// 提示还没到期，候选窗先接管了：那条收回线程必须让位，
    /// 否则用户一上屏就会看到候选条闪一下消失。
    #[test]
    fn claim_cancels_pending_osd_hide() {
        let g = Global::new(Variant::Hans, false, "test");
        let sink = Arc::new(RecSink::default());
        g.set_popup(Some(sink.clone()));
        g.flash_mode_for(Some((10, 20, 2, 20)), 10);
        g.popup_claim(3); // 候选窗接管
        std::thread::sleep(std::time::Duration::from_millis(80));
        assert_eq!(sink.hides.load(Ordering::SeqCst), 0, "有归属时不能收回");
    }

    fn ctx() -> CtxInner {
        CtxInner {
            engine: crate::engine::Engine::new(),
            en: crate::en::EnEngine::new(),
            page: 0,
            focused: true,
            sensitive: false,
            shift_pending: false,
            last_consumed: false,
            cursor: None,
            chinese_override: None,
            program: None,
        }
    }

    /// 中文模式下 Shift+字母 要上屏大写，不能被当成小写拼音吞进组字。
    #[test]
    fn shift_letter_commits_uppercase() {
        let g = Global::new(Variant::Hans, false, "test");
        g.set_im(IM_ZH);
        let mut st = ctx();
        let out = handle_key(&g, &mut st, 'A' as u32, ST_SHIFT, false);
        assert_eq!(out.commit.as_deref(), Some("A"));
        assert!(out.consumed, "大写字母要自己上屏，不能再漏给应用");
        assert!(!st.engine.active(), "大写字母不该进拼音缓冲");
        assert!(!st.shift_pending, "字母按下后松开 Shift 不该再切中英");
    }

    /// Shift 单击（按下后原样松开）要切中英。IBus 前端以前漏了这条分支，
    /// 于是 GNOME 下按 Shift 永远停在中文——判定现在收在 session 里。
    #[test]
    fn shift_click_toggles_only_on_bare_release() {
        let g = Global::new(Variant::Hans, false, "test");
        g.set_im(IM_ZH);
        let mut st = ctx();

        let out = handle_key(&g, &mut st, KS_SHIFT_L, 0, false);
        assert!(!out.consumed, "Shift 本身要留给应用");
        assert!(st.shift_pending, "按下只记账");

        assert!(shift_click(&mut st, KS_SHIFT_L, true), "原样松开算单击");
        let (leftover, _) = toggle_keep_leftover(&g, &mut st);
        assert!(leftover.is_none(), "没有组字就不该有残串");
        assert!(!g.chinese(), "单击应切到英文");
        assert!(!st.shift_pending);
    }

    /// 中间敲过字母再松开 Shift：那是 Shift+字母，不能顺手切中英。
    #[test]
    fn shift_with_letter_does_not_toggle() {
        let g = Global::new(Variant::Hans, false, "test");
        g.set_im(IM_ZH);
        let mut st = ctx();
        handle_key(&g, &mut st, KS_SHIFT_L, 0, false);
        handle_key(&g, &mut st, 'a' as u32, ST_SHIFT, false);
        assert!(
            !shift_click(&mut st, KS_SHIFT_L, true),
            "敲过别的键就不算单击"
        );
        assert!(g.chinese());
    }

    /// 切换时把残留组字串交出来，不能悄悄丢掉用户已经敲的拼音。
    #[test]
    fn toggle_keeps_leftover_composition() {
        let g = Global::new(Variant::Hans, false, "test");
        g.set_im(IM_ZH);
        let mut st = ctx();
        handle_key(&g, &mut st, 'n' as u32, 0, false);
        handle_key(&g, &mut st, 'i' as u32, 0, false);
        handle_key(&g, &mut st, KS_SHIFT_L, 0, false);

        assert!(shift_click(&mut st, KS_SHIFT_L, true));
        let (leftover, _) = toggle_keep_leftover(&g, &mut st);
        assert_eq!(leftover.as_deref(), Some("ni"), "残串要原样带出");
        assert!(!st.engine.active(), "残串交出去后组字要清掉");
        assert!(!g.chinese());
    }

    /// 组字中按 Shift+字母：先把拼音了结（首候选），再上屏大写，
    /// 否则大写字母会插在 preedit 中间，落点由客户端决定。
    #[test]
    fn shift_letter_during_composition_flushes_first() {
        let g = Global::new(Variant::Hans, false, "test");
        g.set_im(IM_ZH);
        let mut st = ctx();
        handle_key(&g, &mut st, 'n' as u32, 0, false);
        let raw = st.engine.input.clone();
        assert!(!raw.is_empty(), "小写字母应进组字");

        let out = handle_key(&g, &mut st, 'B' as u32, ST_SHIFT, false);
        let text = out.commit.expect("组字中按大写要有上屏内容");
        assert!(
            text.ends_with('B'),
            "上屏内容要以大写字母收尾，实际 {text:?}"
        );
        assert!(!st.engine.active(), "上屏后拼音串要清掉");
    }

    /// Caps Lock 造成的大写（state 里没有 Shift）仍算拼音输入：
    /// 否则开着大写锁定就打不了中文了。
    #[test]
    fn capslock_uppercase_stays_pinyin() {
        let g = Global::new(Variant::Hans, false, "test");
        g.set_im(IM_ZH);
        let mut st = ctx();
        let out = handle_key(&g, &mut st, 'N' as u32, ST_CAPSLOCK, false);
        assert!(out.commit.is_none(), "Caps Lock 的大写不该直接上屏");
        assert!(st.engine.active(), "应当照常进拼音缓冲");
    }

    /// 有 per-app 覆盖（默认英文）的上下文：打字应走英文直通，不受全局中文影响。
    #[test]
    fn app_override_en_passes_through_even_if_global_zh() {
        let g = Global::new(Variant::Hans, false, "test");
        g.set_im(IM_ZH);
        let mut st = ctx();
        st.chinese_override = Some(false); // 该应用默认英文
                                           // en_completion 默认关，英文态应纯透传
        let out = handle_key(&g, &mut st, 'a' as u32, 0, false);
        assert!(!out.consumed, "英文态应把按键交回应用");
        assert!(out.commit.is_none(), "英文直通不该提交任何字符");
        assert!(!st.engine.active(), "不该进拼音缓冲");
    }

    /// 有 per-app 覆盖（默认中文）的上下文：打字应走拼音组字，不受全局英文影响。
    #[test]
    fn app_override_zh_composes_even_if_global_en() {
        let g = Global::new(Variant::Hans, false, "test");
        g.set_im(IM_EN);
        let mut st = ctx();
        st.chinese_override = Some(true); // 该应用默认中文
        let out = handle_key(&g, &mut st, 'n' as u32, 0, false);
        // 单按 n 会进组字并消费
        assert!(out.consumed || st.engine.active(), "中文态应开始组字");
    }

    /// 无覆盖时 `eff_chinese` 跟随全局。
    #[test]
    fn eff_chinese_falls_back_to_global() {
        let g = Global::new(Variant::Hans, false, "test");
        g.set_im(IM_EN);
        let st = ctx();
        assert!(!eff_chinese(&g, &st), "无覆盖应跟随全局英文");
    }

    /// `toggle_mode` 对带覆盖的上下文只翻本地，不碰全局；对无覆盖的翻全局。
    #[test]
    fn toggle_mode_respects_override_boundary() {
        let g = Global::new(Variant::Hans, false, "test");
        g.set_im(IM_ZH);

        // 有覆盖：默认中文 -> 翻成英文，全局仍是中文
        let mut st = ctx();
        st.chinese_override = Some(true);
        st.program = Some("workbuddy".into());
        let now = toggle_mode(&g, &mut st);
        assert!(!now, "本地应从中文翻到英文");
        assert_eq!(st.chinese_override, Some(false));
        assert!(g.chinese(), "全局状态不该被 per-app 切换改动");

        // 无覆盖：翻全局
        let mut st2 = ctx();
        let now2 = toggle_mode(&g, &mut st2);
        assert!(!now2, "全局从中文翻到英文");
        assert!(!g.chinese(), "全局状态应被翻转");
    }

    /// Wayland 路径共用的 `key_zh_with`：支持每页 6 条、回车上屏原拼音、翻页与页内序号选词。
    #[test]
    fn key_zh_with_respects_page_size_and_enter_raw() {
        crate::dict::init();
        let mut st = ctx();
        for ch in "yi".chars() {
            let out = key_zh_with(&mut st, ch as u32, 6, true);
            assert!(out.consumed);
        }
        assert!(st.engine.cands.len() > 6, "单音节 yi 候选应超过 6 条");
        let seventh = st.engine.cands[6].clone();

        // 第 0 页下按 7（超过 page_size=6）：不消费
        let out = key_zh_with(&mut st, b'7' as u32, 6, true);
        assert!(!out.consumed);

        // 翻到第 1 页再按 1：应选中全局第 7 条（下标 6）
        let out = key_zh_with(&mut st, KS_EQUAL, 6, true);
        assert!(out.consumed);
        assert_eq!(st.page, 1);
        let out = key_zh_with(&mut st, b'1' as u32, 6, true);
        assert!(out.consumed);
        assert_eq!(out.commit.as_deref(), Some(seventh.as_str()));

        // enter_raw=true：回车提交原始拼音
        for ch in "nihao".chars() {
            key_zh_with(&mut st, ch as u32, 6, true);
        }
        let out = key_zh_with(&mut st, KS_RETURN, 6, true);
        assert!(out.consumed);
        assert_eq!(out.commit.as_deref(), Some("nihao"));
    }

    /// 英文补全 `key_en_with`：保留输入大小写，空格上屏但不吞空格键。
    #[test]
    fn key_en_with_preserves_case_and_forwards_space() {
        let mut st = ctx();
        for ch in ['H', 'e', 'l'] {
            let out = key_en_with(&mut st, ch as u32, 0, 6);
            assert!(out.consumed);
        }
        assert_eq!(st.en.preedit(), "Hel");
        let out = key_en_with(&mut st, KS_SPACE, 0, 6);
        assert!(!out.consumed, "英文空格确认补全后空格本身应透传");
        assert!(
            out.commit.as_deref().unwrap_or("").starts_with("Hel"),
            "应保留首字母大写: {:?}",
            out.commit
        );
    }
}
