//! fcitx5 DBus 前端。
//!
//! 让「内置了 fcitx5-qt / fcitx5-gtk 客户端」的程序用上 xime 的引擎：
//! 微信、WPS、Electron 应用、以及 X11 / GNOME 会话下的任何 GTK/Qt 程序。
//!
//! 与 Wayland 前端的关系：
//! - 与 **fcitx5 守护进程**互斥（都要独占 `org.fcitx.Fcitx5` 服务名）
//! - 与 **xime 自己的 Wayland 前端**可以同时跑（两个进程，见 `packaging/xime-both`）：
//!   应用在启动时各自选一条，X11/XWayland 走这里，Wayland 原生走那边
//! - 共用 `engine` / `dict` / `zh`，不共享任何 Wayland 代码
//! - 候选窗由客户端自绘（Qt / GTK 客户端都声明 ClientSideInputPanel），
//!   所以这里不需要 atlas、render、shm、popup 一行代码——这正是 Wayland
//!   路径上最费劲的部分
//!
//! 环境变量写 `fcitx` 或 `fcitx5` 都能连上：插件的 Key 只是「加载谁」，
//! 走哪套协议由服务名 `org.fcitx.Fcitx5` 是否被占用决定（见文档第十五节）。
//!
//! 协议实现依据 `docs/fcitx5-dbus-frontend.md`，并经 Phase 0/0.5 实测验证。
// zbus 的 #[interface] 宏会为 D-Bus 方法生成带多个参数的包装函数，参数个数由协议决定，
// 不是这里能精简的。
#![allow(clippy::too_many_arguments)]

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use futures_lite::StreamExt;
use zbus::interface;
use zbus::object_server::{ObjectServer, SignalEmitter};
use zbus::Connection;

use crate::en;
use crate::engine::Engine;
use crate::session::PopupSink;
use crate::session::{
    pick_engine, pick_for, snapshot, CtxInner, Global, Outcome, Snapshot, FCITX_LAYOUT_HORIZONTAL,
    IM_EN, IM_ZH, PAGE_SIZE,
};
use crate::zh::Variant;

const IM_PATH: &str = "/org/freedesktop/portal/inputmethod";
const CONTROLLER_PATH: &str = "/controller";
const IC_PREFIX: &str = "/org/freedesktop/portal/inputcontext";
const SERVICE_MAIN: &str = "org.fcitx.Fcitx5";

/// 实际占用的主服务名。
///
/// 默认就是 `SERVICE_MAIN`；`XIME_FCITX_NAME` 允许起一个**隔离实例**：排查候选窗
/// 这类问题时需要开 verbose 观察，但真实服务名被工作实例占着，抢不到就起不来，
/// 又不能用 pkill 打断用户正在用的那份。给个别的名字就能并行跑一份不受干扰的。
fn service_main_name() -> String {
    std::env::var("XIME_FCITX_NAME").unwrap_or_else(|_| SERVICE_MAIN.to_string())
}
/// fcitx5 的 portal 服务名。
///
/// 老版本（如 WPS 内置基于 fcitx-qt5 编译的插件）不认识 `org.fcitx.Fcitx5`，
/// 会按优先级查 `org.fcitx.Fcitx-0`（fcitx4 `/inputmethod`）和
/// `org.freedesktop.portal.Fcitx`（`/org/freedesktop/portal/inputmethod` + `InputMethod1`/`InputContext1`）。
/// 不再空占未实现 `/inputmethod` 的 `org.fcitx.Fcitx-0`，避免误导插件放弃 portal 回退；
/// 改为申请与当前对象路径完全匹配的 `org.freedesktop.portal.Fcitx`。
const SERVICE_PORTAL: &str = "org.freedesktop.portal.Fcitx";

/// 只有占用真实主服务名 `org.fcitx.Fcitx5` 时才一并申请 portal 服务名，
/// 避免 `XIME_FCITX_NAME` 隔离调试实例抢占真实 portal 总线名。
fn portal_service_name_for(main: &str) -> Option<&'static str> {
    if main == SERVICE_MAIN {
        Some(SERVICE_PORTAL)
    } else {
        None
    }
}

/// 能力位（fcitx5-qt 的 flags.h）：注意 Password 是 bit3、Sensitive 是 bit36。
/// 曾经误以为在 bit0/bit1，导致微信（caps=0x1e801800032，bit35 Multiline 置位）
/// 被当成密码框，所有按键都被透传。
const CAP_PASSWORD: u64 = 1 << 3;
const CAP_SENSITIVE: u64 = 1 << 36;

struct InputContext {
    id: u32,
    global: Arc<Global>,
    config: Arc<crate::config::ConfigStore>,
    /// 已应用到的 `[apps]` generation。无锁快路径用：99.99% 的按键直接返回。
    apps_gen: AtomicU64,
    /// 已应用到的 `app-modes.tsv` 指纹（清空记忆也能立即回到 `[apps]`）。
    apps_memory_stamp: AtomicU64,
    inner: Mutex<CtxInner>,
}

/// 自绘候选窗所需的句柄与客户区矩形 `(x, y, w, h)`。
type DrawnHere = Option<(
    std::sync::Arc<dyn crate::session::PopupSink>,
    (i32, i32, i32, i32),
)>;

impl InputContext {
    fn new(
        id: u32,
        global: Arc<Global>,
        config: Arc<crate::config::ConfigStore>,
        apps_gen: u64,
        apps_memory_stamp: u64,
        variant: Variant,
        program: Option<String>,
        chinese_override: Option<bool>,
    ) -> InputContext {
        let mut engine = Engine::new();
        engine.set_variant(variant);
        InputContext {
            id,
            global,
            config,
            apps_gen: AtomicU64::new(apps_gen),
            apps_memory_stamp: AtomicU64::new(apps_memory_stamp),
            inner: Mutex::new(CtxInner {
                engine,
                en: en::EnEngine::new(),
                page: 0,
                focused: false,
                sensitive: false,
                shift_pending: false,
                last_consumed: false,
                cursor: None,
                chinese_override,
                program,
            }),
        }
    }

    /// 解析优先级：用户记忆 > `[apps]` 热重载规则。
    fn resolve_override(
        program: Option<&str>,
        config: &crate::config::ConfigStore,
        memory: Option<bool>,
    ) -> Option<bool> {
        memory.or_else(|| program.and_then(|p| config.app_default(p)))
    }

    /// 已打开的 InputContext 在 FocusIn / 按键时感知 `[apps]` 变化。
    ///
    /// 只更新 `chinese_override`；**绝不清组字状态**——微信每敲一个键都会发
    /// FocusIn，若这里 reset 会把用户正在打的拼音抹掉。
    fn refresh_app_rule_if_needed(&self) {
        self.config.maybe_reload();
        xime_core::learning::maybe_reload();
        let latest = self.config.apps_generation();
        let latest_memory = crate::app_mode::stamp();
        if self.apps_gen.load(Ordering::Acquire) == latest
            && self.apps_memory_stamp.load(Ordering::Acquire) == latest_memory
        {
            return;
        }

        // 快路径未命中才读 program；查 app-modes.tsv 与规则匹配都在锁外。
        let (program, focused) = match self.inner.lock() {
            Ok(st) => (st.program.clone(), st.focused),
            Err(_) => return,
        };
        let memory = program.as_deref().and_then(crate::app_mode::get);
        let new_override = Self::resolve_override(program.as_deref(), &self.config, memory);

        if let Ok(mut st) = self.inner.lock() {
            st.chinese_override = new_override;
            self.apps_gen.store(latest, Ordering::Release);
            self.apps_memory_stamp
                .store(latest_memory, Ordering::Release);
        }
        if focused {
            self.global.set_active_override(new_override);
        }
    }

    fn sync_variant(&self) {
        let v = self.global.variant();
        if let Ok(mut st) = self.inner.lock() {
            st.engine.set_variant(v);
        }
    }

    /// 锁内完成按键处理，返回要在锁外执行的动作。
    ///
    /// `release` 对应 DBus 上的第四个参数（协议名就叫 `isRelease`）：**true 是松开**。
    /// 早先当成 isPress 用，靠「松开事件跟随上次消费结果」蒙对了组字，
    /// 但新组字的第一个键必然漏给应用（此时 last_consumed 还是 false），
    /// 于是出现「n你好」这种首字母残留。
    fn handle_key(&self, keyval: u32, state: u32, release: bool) -> Outcome {
        let mut st = match self.inner.lock() {
            Ok(s) => s,
            Err(_) => return Outcome::ignore(),
        };
        crate::session::handle_key(&self.global, &mut st, keyval, state, release)
    }

    /// Shift 单击判定：按下时只记了 `shift_pending`，松开这一拍才算
    fn shift_click(&self, keyval: u32, release: bool) -> bool {
        match self.inner.lock() {
            Ok(mut st) => crate::session::shift_click(&mut st, keyval, release),
            Err(_) => false,
        }
    }

    /// 切中英并把残串带出来；提示在锁外弹（`flash_mode` 要拿 Global 的锁，
    /// 还会起一条 900 ms 的收回线程，不该压在这个上下文的互斥量里）
    fn toggle_keep_leftover(&self) -> Option<String> {
        let (leftover, rect) = match self.inner.lock() {
            Ok(mut st) => crate::session::toggle_keep_leftover(&self.global, &mut st),
            Err(_) => return None,
        };
        self.global.flash_mode(rect);
        leftover
    }
}

#[interface(name = "org.fcitx.Fcitx.InputContext1")]
impl InputContext {
    #[zbus(signal)]
    async fn commit_string(emitter: &SignalEmitter<'_>, text: &str) -> zbus::Result<()>;

    #[zbus(name = "UpdateFormattedPreedit")]
    #[zbus(signal)]
    async fn update_formatted_preedit(
        emitter: &SignalEmitter<'_>,
        text: Vec<(String, i32)>,
        cursorpos: i32,
    ) -> zbus::Result<()>;

    #[zbus(name = "UpdateClientSideUI")]
    #[zbus(signal)]
    #[allow(clippy::too_many_arguments)]
    async fn update_client_side_ui(
        emitter: &SignalEmitter<'_>,
        preedit: Vec<(String, i32)>,
        cursorpos: i32,
        aux_up: Vec<(String, i32)>,
        aux_down: Vec<(String, i32)>,
        candidates: Vec<(String, String)>,
        candidate_index: i32,
        layout_hint: i32,
        has_prev: bool,
        has_next: bool,
    ) -> zbus::Result<()>;

    async fn focus_in(&self) {
        // 只记状态，绝不在这里清组字/推空 UI：微信每敲一个键都会发一次
        // FocusIn，清一次就等于把用户正在打的拼音抹掉。
        self.refresh_app_rule_if_needed();
        let ov = match self.inner.lock() {
            Ok(mut st) => {
                st.focused = true;
                st.chinese_override
            }
            Err(_) => None,
        };
        // 告诉全局「现在焦点在哪个状态的应用上」，状态栏/切换提示据此显示。
        // 注意：FocusIn 可能每键都来，这里只写一个 Option，代价可忽略。
        self.global.set_active_override(ov);
        self.global.log(&format!("ic{} FocusIn", self.id));
    }

    async fn focus_out(&self) {
        if let Ok(mut st) = self.inner.lock() {
            st.focused = false;
            st.reset_all();
            st.shift_pending = false;
        }
        // 焦点离开后不再有「活跃应用」的概念，显示回到全局状态
        self.global.set_active_override(None);
        // 自绘窗口不归客户端管，失焦得自己收——但**只能收自己的**。
        // 候选窗是进程级唯一的，多个输入上下文（终端、浏览器、启动器各一个）
        // 同时存在时，任一失焦都收窗会把别人正在显示的候选条一起抹掉，
        // 表现为「候选窗偶发闪没」。
        self.global.popup_hide_if_owner(self.id);
        // 把候选窗归属一并记下来：排查「闪没」时要看清是谁把它收掉的
        let owner = self.global.popup_owner();
        self.global
            .log(&format!("ic{} FocusOut（候选窗归属 {owner:?}）", self.id));
    }

    async fn reset(&self) {
        if let Ok(mut st) = self.inner.lock() {
            st.reset_all();
            st.shift_pending = false;
            st.last_consumed = false;
        }
        self.global.popup_hide_if_owner(self.id);
    }

    async fn set_cursor_rect(&self, x: i32, y: i32, w: i32, h: i32) {
        if let Ok(mut st) = self.inner.lock() {
            st.cursor = Some((x, y, w, h));
        }
        // 记进全局：切换提示在拿不到本上下文光标时靠它定位
        self.global.remember_rect(Some((x, y, w, h)));
        self.global
            .log(&format!("ic{} 光标矩形 {}x{} @{x},{y}", self.id, w, h));
    }

    async fn set_cursor_rect_v2(&self, x: i32, y: i32, w: i32, h: i32, scale: f64) {
        if let Ok(mut st) = self.inner.lock() {
            st.cursor = Some((x, y, w, h));
        }
        self.global.remember_rect(Some((x, y, w, h)));
        self.global.log(&format!(
            "ic{} 光标矩形 {}x{} @{x},{y} 缩放{scale}",
            self.id, w, h
        ));
    }

    async fn set_supported_capability(&self, caps: u64) {
        self.global
            .log(&format!("ic{} 支持能力 {caps:#x}", self.id));
    }

    async fn set_capability(&self, caps: u64) {
        // 密码框 / 敏感输入：不保留任何组字状态
        let sensitive = (caps & (CAP_PASSWORD | CAP_SENSITIVE)) != 0;
        if let Ok(mut st) = self.inner.lock() {
            st.sensitive = sensitive;
            if sensitive {
                st.reset_all();
            }
        }
        self.global.log(&format!(
            "ic{} 当前能力 {caps:#x} 敏感={sensitive}",
            self.id
        ));
    }

    async fn set_surrounding_text(&self, text: String, cursor: u32, anchor: u32) {
        self.global.log(&format!(
            "ic{} 周边文本 {:?} cursor={cursor} anchor={anchor}",
            self.id,
            truncate(&text, 40)
        ));
    }

    async fn set_surrounding_text_position(&self, _cursor: u32, _anchor: u32) {}

    // 必须显式写名字：zbus 会把 destroy_ic 转成 DestroyIc，而 fcitx5 官方接口
    // 叫 DestroyIC（大写 IC）。拼错的那段时间里，客户端每次调用都收到
    // UnknownMethod，于是 /inputcontext/N 永不回收、无限累积。
    #[zbus(name = "DestroyIC")]
    async fn destroy_ic(&self, #[zbus(object_server)] server: &ObjectServer) {
        let path = format!("{IC_PREFIX}/{}", self.id);
        self.global.forget_context(&path);
        // 上下文没了，它名下的候选窗归属也要一并清掉，否则下一个上下文
        // 出窗时会被这条陈旧记录挡住收窗路径
        self.global.popup_forget(self.id);
        let server = server.clone();
        let global = self.global.clone();
        let id = self.id;
        // 不在这里直接 remove：此刻这个对象正在被派发（对象表上还挂着本次调用），
        // 同线程里取写锁会和派发路径打架。挪到独立线程回收——派发一结束它就拿到锁，
        // 效果等同于「调用返回后立刻销毁」，而 /inputcontext/N 不再无限累积。
        std::thread::spawn(move || {
            zbus::block_on(async move {
                match server.remove::<InputContext, _>(path.as_str()).await {
                    Ok(true) => global.log(&format!("ic{id} DestroyIC，已回收 {path}")),
                    Ok(false) => global.log(&format!("ic{id} DestroyIC，{path} 已不在对象表")),
                    Err(e) => global.log(&format!("ic{id} DestroyIC 回收 {path} 失败: {e}")),
                }
            });
        });
    }

    async fn process_key_event(
        &self,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
        keyval: u32,
        keycode: u32,
        state: u32,
        release: bool,
        _time: u32,
    ) -> bool {
        self.refresh_app_rule_if_needed();
        self.global.sync_shared();
        self.sync_variant();
        let out = self.handle_key(keyval, state, release);

        // 切换中英时先把残留的组字串取出来，随后原样提交 —— 与 fcitx5 一致，
        // 用户按 Shift 不该把已经敲的拼音丢掉。判定与动作都在 session 里，
        // 三个前端共用一份：IBus 以前漏了这段，GNOME 下按 Shift 切不动。
        // toggle_keep_leftover 内部走 toggle_mode，per-app 覆盖同样生效。
        let toggled = self.shift_click(keyval, release);
        let leftover = if toggled {
            self.toggle_keep_leftover()
        } else {
            None
        };

        let has_commit = out.commit.as_deref().is_some_and(|s| !s.is_empty()) || leftover.is_some();

        // 顺序严格照 fcitx5：
        //   有提交时  UI(收候选窗) → CommitString → FormattedPreedit(空)
        //   只是组字  UI → FormattedPreedit
        // 把「清 preedit」提前到 Commit 之前，GTK 会按旧 preedit 定位光标，
        // 表现为插入文本后光标跳回行首。
        if let Some(snap) = out.ui {
            if has_commit {
                self.push_ui_commit(&emitter, &snap).await;
            } else {
                self.push_ui(&emitter, snap).await;
            }
        } else if toggled {
            let empty = Snapshot::empty();
            if has_commit {
                self.push_ui_commit(&emitter, &empty).await;
            } else {
                self.push_ui(&emitter, empty).await;
            }
        }

        for text in [out.commit, leftover].into_iter().flatten() {
            if !text.is_empty() {
                self.global.log(&format!("ic{} commit {:?}", self.id, text));
                let _ = Self::commit_string(&emitter, &text).await;
            }
        }

        if has_commit {
            self.push_formatted(&emitter, &Snapshot::empty()).await;
        }

        if self.global_verbose() {
            self.global.log(&format!(
                "ic{} 按键 keyval={keyval:#x} code={keycode} state={state:#x} 松开={release} -> 消费={}",
                self.id, out.consumed
            ));
        }
        out.consumed
    }

    /// 客户端点候选窗的翻页按钮时调用。信号只能从方法里发，所以这里注入
    /// emitter —— 空实现会让微信/GTK 的翻页箭头点了没反应。
    async fn prev_page(&self, #[zbus(signal_emitter)] emitter: SignalEmitter<'_>) {
        self.shift_page(&emitter, false).await;
    }

    async fn next_page(&self, #[zbus(signal_emitter)] emitter: SignalEmitter<'_>) {
        self.shift_page(&emitter, true).await;
    }

    async fn select_candidate(
        &self,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
        index: i32,
    ) {
        let text = {
            let mut st = match self.inner.lock() {
                Ok(s) => s,
                Err(_) => return,
            };
            // 客户端给的是「当前页内序号」，不是全局序号
            let zh_idx = st.page * PAGE_SIZE + index.max(0) as usize;
            let en_key = st.en.raw();
            let t = pick_engine(&st.engine, zh_idx)
                .or_else(|| pick_for(&en_key, index.max(0) as usize, &st.en.cands));
            if t.is_some() {
                st.reset_all();
            }
            t
        };
        if let Some(t) = text {
            self.global
                .log(&format!("ic{} 选词 {index} -> {:?}", self.id, t));
            self.push_ui(&emitter, Snapshot::empty()).await;
            let _ = Self::commit_string(&emitter, &t).await;
        }
    }

    async fn invoke_action(&self, _action: u32, _cursor: i32) {}

    async fn show_virtual_keyboard(&self) {}

    async fn hide_virtual_keyboard(&self) {}

    async fn is_virtual_keyboard_visible(&self) -> bool {
        false
    }
}

impl InputContext {
    fn global_verbose(&self) -> bool {
        self.global.inner.lock().map(|g| g.verbose).unwrap_or(false)
    }

    /// 本上下文的有效中英状态：有 per-app 覆盖用它，否则跟随全局。
    fn effective_chinese(&self) -> bool {
        let ov = self.inner.lock().ok().and_then(|st| st.chinese_override);
        ov.unwrap_or_else(|| self.global.chinese())
    }

    /// 翻页：中文候选最多 128 条而一屏只放 9 条，边界处不动（不循环）
    async fn shift_page(&self, emitter: &SignalEmitter<'_>, forward: bool) {
        let snap = {
            let mut st = match self.inner.lock() {
                Ok(s) => s,
                Err(_) => return,
            };
            let total = st.engine.cands.len();
            if forward {
                if (st.page + 1) * PAGE_SIZE < total {
                    st.page += 1;
                }
            } else {
                st.page = st.page.saturating_sub(1);
            }
            snapshot(&st)
        };
        self.push_ui(emitter, snap).await;
    }

    /// 组字中的常规刷新：候选窗 + 输入框内预编辑，两条一起发
    async fn push_ui(&self, emitter: &SignalEmitter<'_>, snap: Snapshot) {
        self.push_ui_client(emitter, &snap).await;
        self.push_formatted(emitter, &snap).await;
    }

    /// 自绘模式下：拿到了光标矩形和弹窗句柄，就由 xime 自己出窗
    fn drawn_here(&self) -> DrawnHere {
        let popup = self.global.popup()?;
        let rect = self.inner.lock().ok().and_then(|st| st.cursor)?;
        // fcitx5 的 `SetCursorRect` 给的是「相对应用客户区」的坐标，layer-shell
        // 定位要的是屏幕坐标。客户区左上角由 KWin 脚本推来（app_name::window_offset）。
        // 少了这一步，候选窗会被画到窗口装饰上方：窗口越大偏得越离谱。
        let (ox, oy) = crate::app_name::window_offset();
        Some((popup, (rect.0 + ox, rect.1 + oy, rect.2, rect.3)))
    }

    /// 提交前的 UI 收尾。自绘模式下直接收窗：候选马上失效，画出来只会闪一下。
    /// 客户端自绘模式保持原样——先把高亮项推给客户端，再发 CommitString。
    async fn push_ui_commit(&self, emitter: &SignalEmitter<'_>, snap: &Snapshot) {
        if self.drawn_here().is_some() {
            self.global.popup_hide_if_owner(self.id);
            return;
        }
        self.push_ui_client(emitter, snap).await;
    }

    /// 只发 UpdateClientSideUI（候选窗、辅助行、像素级定位）
    async fn push_ui_client(&self, emitter: &SignalEmitter<'_>, snap: &Snapshot) {
        // 自己画候选窗时完全不发这条信号：客户端一旦收到就会画它自己那套，
        // 两边同时出窗会叠成两层。没有光标矩形（客户端没报过）则照旧交给客户端。
        if std::env::var_os("XIME_DIAG_UI").is_some() {
            let has_popup = self.global.popup().is_some();
            let cursor = self.inner.lock().ok().and_then(|st| st.cursor);
            eprintln!(
                "xime-dbus: [diag] push_ui popup={has_popup} cursor={cursor:?} cands={} preedit={:?}",
                snap.cands.len(),
                snap.preedit
            );
        }
        if let Some((popup, rect)) = self.drawn_here() {
            if snap.cands.is_empty() {
                self.global.popup_hide_if_owner(self.id);
            } else {
                let mode = if self.effective_chinese() {
                    crate::popup::Mode::Zh
                } else {
                    crate::popup::Mode::En
                };
                // 先登记归属再出窗：随后任何别的上下文失焦都不会把它收掉
                self.global.popup_claim(self.id);
                if std::env::var_os("XIME_DIAG_UI").is_some() {
                    eprintln!(
                        "xime-dbus: [diag] 自绘出窗 rect={rect:?} cands={} sel={}",
                        snap.cands.len(),
                        snap.sel
                    );
                }
                let frame = crate::popup::CandidateFrame {
                    preedit: snap.preedit.clone(),
                    cands: snap.cands.clone(),
                    selected: snap.sel,
                    page_index: snap.page,
                    page_count: snap.page_count,
                    has_prev: snap.has_prev,
                    has_next: snap.has_next,
                    mode,
                };
                popup.show_frame(rect, &frame);
            }
            return;
        }
        let preedit = if snap.preedit.is_empty() {
            Vec::new()
        } else {
            vec![(snap.preedit.clone(), 1)] // 1 = Underline
        };
        // 与 fcitx5 对齐：没有组字串时 cursorpos 给 -1，hint 给 0
        let cursor = if snap.preedit.is_empty() {
            -1
        } else {
            snap.preedit.chars().count() as i32
        };
        let cands: Vec<(String, String)> = snap
            .cands
            .iter()
            .take(PAGE_SIZE)
            .map(|c| (c.clone(), String::new()))
            .collect();
        let hint = if cands.is_empty() {
            0
        } else {
            FCITX_LAYOUT_HORIZONTAL
        };
        let _ = Self::update_client_side_ui(
            emitter,
            preedit,
            cursor,
            Vec::new(),
            Vec::new(),
            cands,
            snap.sel as i32,
            hint,
            snap.has_prev,
            snap.has_next,
        )
        .await;
    }

    /// 只发 UpdateFormattedPreedit（输入框内的下划线预编辑）
    async fn push_formatted(&self, emitter: &SignalEmitter<'_>, snap: &Snapshot) {
        let seg = if snap.preedit.is_empty() {
            Vec::new()
        } else {
            vec![(snap.preedit.clone(), 1)]
        };
        // cursorpos 是**预编辑内部**的光标偏移，必须给实际长度：
        // 写 0 会让客户端把光标摆在拼音最前面，看起来就是「光标跳到行首」，
        // 之后敲的字也插到拼音前面去。空串时给 0（此时该字段无意义）。
        let cursor = snap.preedit.chars().count() as i32;
        let _ = Self::update_formatted_preedit(emitter, seg, cursor).await;
    }
}

fn truncate(s: &str, n: usize) -> String {
    let v: String = s.chars().take(n).collect();
    if s.chars().count() > n {
        format!("{v}…")
    } else {
        v
    }
}

// ---------------------------------------------------------------------------
// InputMethod1：创建输入上下文
// ---------------------------------------------------------------------------

struct InputMethod {
    global: Arc<Global>,
    variant: Variant,
    /// 共享配置。改 `[apps]` 时原地更新，不重绑任何 D-Bus 对象。
    config: Arc<crate::config::ConfigStore>,
}

#[interface(name = "org.fcitx.Fcitx.InputMethod1")]
impl InputMethod {
    async fn create_input_context(
        &self,
        #[zbus(object_server)] server: &ObjectServer,
        #[zbus(connection)] _conn: &Connection,
        #[zbus(header)] header: zbus::message::Header<'_>,
        kvs: Vec<(String, String)>,
    ) -> zbus::fdo::Result<(zbus::OwnedObjectPath, Vec<u8>)> {
        let id = self.global.alloc_id();
        let path = format!("{IC_PREFIX}/{id}");

        // 客户端在 kvs 里给 program（应用名）。有值才谈得上「按应用」，
        // 并据此解析这个上下文的初始中英状态。
        let program = kvs
            .iter()
            .find(|(k, _)| k == "program")
            .map(|(_, v)| v.as_str())
            .filter(|v| !v.is_empty() && *v != "?");
        let program = program.map(|s| s.to_string());

        // 新建上下文前先看一眼磁盘：用户刚改完 [apps] 后立刻打开新窗口也应生效。
        self.config.maybe_reload();
        xime_core::learning::maybe_reload();

        // 解析顺序：上次记住的 > [apps] 配置规则 > None（跟随全局）。
        let chinese_override = program
            .as_deref()
            .and_then(|p| crate::app_mode::get(p).or_else(|| self.config.app_default(p)));

        let ctx = InputContext::new(
            id,
            self.global.clone(),
            self.config.clone(),
            self.config.apps_generation(),
            crate::app_mode::stamp(),
            self.variant,
            program.clone(),
            chinese_override,
        );
        server
            .at(path.as_str(), ctx)
            .await
            .map_err(|e| zbus::fdo::Error::Failed(format!("注册 {path} 失败: {e}")))?;

        // 记下调用方（客户端）的唯一名，它断开时据此销毁这个 IC
        if let Some(owner) = header.sender() {
            self.global
                .register_context(owner.as_str().to_string(), path.clone());
        }

        let prog_label = program.as_deref().unwrap_or("?");
        let mode_note = match chinese_override {
            Some(true) => " 默认中文",
            Some(false) => " 默认英文",
            None => " 跟随全局",
        };
        self.global.log(&format!(
            "CreateInputContext -> {path}（program={prog_label}{mode_note}）"
        ));

        let op = zbus::OwnedObjectPath::try_from(path)
            .map_err(|e| zbus::fdo::Error::Failed(format!("路径非法: {e}")))?;
        // 客户端用它做去重；生成一个伪 UUID
        let uuid = {
            let n = id as u128 ^ 0x9e37_79b9_7f4a_7c15;
            n.to_be_bytes().to_vec()
        };
        Ok((op, uuid))
    }

    fn version(&self) -> u32 {
        1
    }
}

// ---------------------------------------------------------------------------
// Controller1：状态栏 / 外部工具读输入法状态
// ---------------------------------------------------------------------------
//
// 真 fcitx5 在 /controller 上开了 org.fcitx.Fcitx.Controller1。omarchy 的状态栏
// （indicator.py）每 500ms 读一次 CurrentInputMethodGroup，读不到就整个输入法
// 指示器失效；某些应用也靠它判断「现在是不是中文」。xime 之前完全没有这个
// 对象，DBus 上一片 Unknown object，这就是「别的应用输入法像是坏了」的一部分。

/// fcitx5 的输入法条目结构：a(ssssssb)
type ImEntry = (
    String, // 唯一名
    String, // 显示名
    String, // 图标
    String, // 文字图标
    String, // 标签（状态栏直接显示这个）
    String, // 语言
    bool,   // 是否可配置
);

const GROUP: &str = "Default";

fn entry_zh() -> ImEntry {
    (
        IM_ZH.to_string(),
        "拼音".to_string(),
        String::new(),
        String::new(),
        "中".to_string(),
        "zh_CN".to_string(),
        false,
    )
}

fn entry_en() -> ImEntry {
    (
        IM_EN.to_string(),
        "English".to_string(),
        String::new(),
        String::new(),
        "英".to_string(),
        "en_US".to_string(),
        false,
    )
}

struct Controller {
    global: Arc<Global>,
    config: Arc<crate::config::ConfigStore>,
}

#[interface(name = "org.fcitx.Fcitx.Controller1")]
impl Controller {
    fn current_input_method(&self) -> String {
        self.global.im_name().to_string()
    }

    fn current_input_method_group(&self) -> String {
        GROUP.to_string()
    }

    /// 这里是 **6 个独立出参**（不是单个结构体）：omarchy 的状态栏直接按
    /// `info[4]` 取标签、`info[5]` 取语言，多包一层会 IndexError 把指示器打挂。
    fn current_input_method_info(&self) -> (String, String, String, String, String, String) {
        let e = if self.global.active_chinese() {
            entry_zh()
        } else {
            entry_en()
        };
        (e.0, e.1, e.2, e.3, e.4, e.5)
    }

    fn available_input_methods(&self) -> Vec<ImEntry> {
        vec![entry_en(), entry_zh()]
    }

    fn input_method_groups(&self) -> Vec<String> {
        vec![GROUP.to_string()]
    }

    fn input_method_group_info(&self, _group: &str) -> (String, Vec<ImEntry>) {
        (String::new(), vec![entry_en(), entry_zh()])
    }

    #[zbus(name = "SetCurrentIM")]
    fn set_current_im(&self, im: &str) -> bool {
        self.global.set_im(im)
    }

    fn set_current_input_method_group(&self, _group: &str) -> bool {
        true
    }

    fn activate(&self) {
        self.global.set_im(IM_ZH);
    }

    fn deactivate(&self) {
        self.global.set_im(IM_EN);
    }

    fn toggle(&self) {
        self.global.toggle();
        // 状态栏 / 快捷键触发的切换也给出同样的视觉反馈，
        // 否则「点了没反应」会让人反复点。这里没有光标，用全局记住的上一次位置。
        self.global.flash_mode(None);
    }

    fn refresh(&self) {}

    fn reload_config(&self) {
        // 设置页保存后主动通知：绕过节流，0ms 生效。
        if self.config.force_reload() {
            eprintln!("xime-dbus: 配置已重载（Controller1::ReloadConfig）");
        }
    }

    fn configure(&self) {}

    async fn restart(&self) {}

    async fn exit(&self) {}

    #[zbus(name = "CurrentUI")]
    fn current_ui(&self) -> String {
        "xime".to_string()
    }

    fn can_restart(&self) -> bool {
        false
    }

    fn check_update(&self) -> bool {
        false
    }
}

// ---------------------------------------------------------------------------
// 入口
// ---------------------------------------------------------------------------

/// 装候选窗：按后端优先级挑一个能用的。
///
/// 顺序不是随手排的：Wayland 会话里 layer-shell 是唯一能压住启动器（overlay 层）
/// 的方案，X11 窗口永远在它下面；X11 会话里没有 layer-shell，只能走
/// override-redirect。两者都失败就回到协议默认——`UpdateClientSideUI` 交客户端自绘。
fn install_popup(
    global: &Arc<Global>,
    backend: crate::config::PopupBackend,
    config: Arc<crate::config::ConfigStore>,
) {
    use crate::config::PopupBackend;
    if matches!(backend, PopupBackend::Client) {
        eprintln!("xime-dbus: 候选窗交给客户端自绘（popup_backend=client）");
        return;
    }

    if matches!(backend, PopupBackend::Auto | PopupBackend::Layer) {
        if let Some(p) = crate::layer_popup::Popup::spawn(config.clone()) {
            eprintln!(
                "xime-dbus: 候选窗由 xime 自绘（后端 {}，配置 popup_backend={}）",
                p.backend(),
                backend.label()
            );
            global.set_popup(Some(std::sync::Arc::new(p)));
            return;
        }
        if matches!(backend, PopupBackend::Layer) {
            eprintln!("xime-dbus: 指定的 layer-shell 不可用，候选窗交给客户端自绘");
            return;
        }
        eprintln!("xime-dbus: layer-shell 不可用，退回 X11 自绘候选窗");
    }

    match crate::x11_popup::Popup::spawn(config) {
        Some(p) => {
            eprintln!(
                "xime-dbus: 候选窗由 xime 自绘（后端 {}，配置 popup_backend={}）",
                p.backend(),
                backend.label()
            );
            global.set_popup(Some(std::sync::Arc::new(p)));
        }
        None => eprintln!("xime-dbus: 自绘候选窗不可用，改由客户端自绘"),
    }
}

pub fn run(
    variant: Variant,
    verbose: bool,
    config: Arc<crate::config::ConfigStore>,
) -> Result<(), String> {
    let global = Global::new(variant, verbose, "xime-dbus");
    run_with_global(global, variant, config, true, None)
}

/// 设置页保存后 best-effort 通知运行中的 xime 立即重载配置。
///
/// 独立短命线程 + fire-and-forget：D-Bus 服务没运行、总线假死或超时都
/// 不阻塞设置页保存。手改 `config.ini` 仍由 400ms 节流的 `maybe_reload()` 兜底。
pub(crate) fn notify_reload_config() {
    let _ = std::thread::Builder::new()
        .name("xime-reload-notify".into())
        .spawn(|| {
            let _ = futures_lite::future::block_on(async {
                let conn = zbus::Connection::session().await.ok()?;
                conn.call_method(
                    Some(SERVICE_MAIN),
                    CONTROLLER_PATH,
                    Some("org.fcitx.Fcitx.Controller1"),
                    "ReloadConfig",
                    &(),
                )
                .await
                .ok()?;
                Some(())
            });
        });
}

/// 同进程运行的 DBus 前端句柄（`xime --both`）。
pub(crate) struct DbusHandle {
    /// 是否成功拿到 `org.fcitx.Fcitx5`（false = 被真 fcitx5 占了，线程已退出）。
    pub(crate) owned: bool,
    pub(crate) join: std::thread::JoinHandle<Result<(), String>>,
}

/// 在后台线程启动 DBus 前端，与 Wayland 前端共享同一份 `Global`。
///
/// 握手最多等 3 秒拿「是否拿到服务名」。拿不到时线程自行退出、返回
/// `owned = false`，**不会**调用 `std::process::exit` 连坐 Wayland 前端。
pub(crate) fn spawn_in_process(
    global: Arc<Global>,
    variant: Variant,
    config: Arc<crate::config::ConfigStore>,
) -> Option<DbusHandle> {
    let (ready_tx, ready_rx) = std::sync::mpsc::channel();
    let join = std::thread::Builder::new()
        .name("xime-dbus".into())
        .spawn(move || run_with_global(global, variant, config, false, Some(ready_tx)))
        .ok()?;
    let owned = ready_rx
        .recv_timeout(std::time::Duration::from_secs(3))
        .unwrap_or(false);
    Some(DbusHandle { owned, join })
}

/// DBus 前端的共享实现。
///
/// `exit_on_name_loss`：独立 `--dbus` 模式为 true（保持原来的 `exit(3)` 语义）；
/// `--both` 同进程模式为 false，丢失服务名时只结束本线程。
pub(crate) fn run_with_global(
    global: Arc<Global>,
    variant: Variant,
    config: Arc<crate::config::ConfigStore>,
    exit_on_name_loss: bool,
    mut ready_tx: Option<std::sync::mpsc::Sender<bool>>,
) -> Result<(), String> {
    let popup_backend = config.popup_backend();

    let im = InputMethod {
        global: global.clone(),
        variant,
        config: config.clone(),
    };

    let svc = service_main_name();

    zbus::block_on(async move {
        let conn = match zbus::connection::Builder::session()
            .name(svc.as_str())
            .serve_at(IM_PATH, im)
            .serve_at(
                CONTROLLER_PATH,
                Controller {
                    global: global.clone(),
                    config: config.clone(),
                },
            )
            .build()
            .await
        {
            Ok(c) => c,
            Err(e) => {
                let msg = format!("连上总线并申请 {svc} 失败（可能有 fcitx5 在跑）: {e}");
                if let Some(tx) = ready_tx.take() {
                    let _ = tx.send(false);
                }
                if exit_on_name_loss {
                    return Err(msg);
                }
                eprintln!("xime-dbus: {msg}；同进程 DBus 前端跳过，Wayland 前端继续运行");
                return Ok(());
            }
        };

        if let Some(tx) = ready_tx.take() {
            let _ = tx.send(true);
        }

        // 候选窗只在成功拿到服务名之后再起：抢名失败时不留悬空的 popup 线程。
        install_popup(&global, popup_backend, config.clone());

        // 申请 portal 服务名：让不认识 org.fcitx.Fcitx5 的 fcitx-qt5 客户端（如 WPS）
        // 走 /org/freedesktop/portal/inputmethod + InputMethod1/InputContext1 接入。
        let portal_ok = if let Some(portal) = portal_service_name_for(&svc) {
            match conn.request_name(portal).await {
                Ok(_) => true,
                Err(e) => {
                    eprintln!("xime-dbus: 附加服务名 {portal} 未申请到（{e}），通常无碍");
                    false
                }
            }
        } else {
            false
        };

        if portal_ok {
            eprintln!("xime-dbus: 已接管 {svc} 与 {SERVICE_PORTAL}，等待客户端连接");
        } else {
            eprintln!("xime-dbus: 已接管 {svc}，等待客户端连接");
        }

        // 监听客户端断开：NameOwnerChanged 的 new_owner 变空 = 该唯一名被总线回收，
        // 据此销毁它创建的 input context，避免 busctl tree 里残留 /inputcontext/N。
        let dbus = zbus::fdo::DBusProxy::new(&conn)
            .await
            .map_err(|e| format!("建 DBusProxy 失败: {e}"))?;
        let mut stream = dbus
            .receive_name_owner_changed()
            .await
            .map_err(|e| format!("监听 NameOwnerChanged 失败: {e}"))?;
        let server = conn.object_server().clone();
        while let Some(sig) = stream.next().await {
            let args = match sig.args() {
                Ok(a) => a,
                Err(_) => continue,
            };
            if args.new_owner().is_some() {
                continue;
            }
            // 自己的主服务名被回收/被顶替：这一份已经没用了——客户端再也找不到它，
            // 而进程还活着会让 xime-both 的 start_dbus 误判「已经在跑」而拒绝重启，
            // 结果是服务名空着、应用去激活系统 fcitx5（2026-12-12 实际踩到）。
            // 直接退出，把位置让给能重新接管服务名的新实例。
            if args.name().as_str() == svc {
                if exit_on_name_loss {
                    eprintln!("xime-dbus: 丢失服务名 {svc}，退出以便重新接管");
                    std::process::exit(3);
                }
                // --both：绝不能 exit，否则同进程的 Wayland 前端会被一起杀掉。
                eprintln!("xime-dbus: 丢失服务名 {svc}，停止 DBus 线程（Wayland 前端继续运行）");
                break;
            }
            let owner = args.name().as_str().to_string();
            for p in global.take_contexts(&owner) {
                let _ = server.remove::<InputContext, _>(p.as_str()).await;
                // 候选窗归属必须一起清：客户端不调 DestroyIC 而是直接断开时走的是
                // 这条路径，只回收对象会留下一个永远指向死 IC 的归属记录。
                // 后果不是「没人收窗」这么轻——`popup_hide_if_owner` 会因为归属对不上
                // 一律不动作，候选条留在屏幕上；切换提示的收窗判断也会一直跳过。
                if let Some(id) = p.rsplit('/').next().and_then(|s| s.parse::<u32>().ok()) {
                    global.popup_forget(id);
                }
                global.log(&format!("客户端 {owner} 断开，回收 {p}"));
            }
        }
        Ok::<(), String>(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{AppRule, CliOverrides, ConfigStore, Settings};

    fn test_context(store: &Arc<ConfigStore>, program: &str) -> InputContext {
        InputContext::new(
            1,
            Global::with_initial(true, Variant::Hans, false, "test"),
            store.clone(),
            store.apps_generation(),
            crate::app_mode::stamp(),
            Variant::Hans,
            Some(program.to_string()),
            None,
        )
    }

    #[test]
    fn existing_input_context_picks_up_reloaded_app_rule() {
        let store = ConfigStore::from_settings(Settings::default(), CliOverrides::default());
        let ctx = test_context(&store, "xime-test-nonexistent-app");
        assert_eq!(ctx.inner.lock().unwrap().chinese_override, None);

        let mut settings = store.settings_snapshot();
        settings.apps.push(AppRule {
            pattern: "xime-test-nonexistent-app".into(),
            chinese: false,
        });
        assert!(store.replace_for_test(settings));

        ctx.refresh_app_rule_if_needed();
        assert_eq!(
            ctx.inner.lock().unwrap().chinese_override,
            Some(false),
            "已打开的 InputContext 应感知 [apps] 热重载"
        );
    }

    #[test]
    fn app_mode_memory_still_overrides_reloaded_app_rule() {
        let store = ConfigStore::from_settings(Settings::default(), CliOverrides::default());
        let mut settings = store.settings_snapshot();
        settings.apps.push(AppRule {
            pattern: "xime-test-nonexistent-app".into(),
            chinese: false,
        });
        store.replace_for_test(settings);

        assert_eq!(
            InputContext::resolve_override(Some("xime-test-nonexistent-app"), &store, Some(true)),
            Some(true),
            "用户记忆必须压过 [apps] 规则"
        );
    }

    #[test]
    fn portal_service_name_only_claimed_for_main_instance() {
        assert_eq!(
            portal_service_name_for(SERVICE_MAIN),
            Some("org.freedesktop.portal.Fcitx")
        );
        assert_eq!(portal_service_name_for("org.fcitx.Fcitx5.Debug"), None);
    }
}
