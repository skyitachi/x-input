//! IBus 前端：让 xime 在 GNOME 上工作。
//!
//! 背景：Mutter 至今（51）不实现 `zwp_input_method_v2`，wayland.app 的合成器
//! 支持表里它就是 `x`；GNOME 的输入法只有 IBus 一条路。更要紧的是 GTK4 应用
//! 和 Firefox / Chromium / Electron 的 Wayland 模式**完全无视 `GTK_IM_MODULE`**，
//! 只走 `text-input-v3` → mutter → IBus，所以 `--dbus` 前端在 GNOME 上覆盖不到
//! 它们。要补齐，只能让 xime 自己变成一个 IBus 引擎。
//!
//! 架构（与 fcitx5 DBus 前端并列的第三个前端，三者共用 `session` 状态机）：
//!
//! - 进程连 **ibus-daemon 自己的总线**，申请 `org.freedesktop.IBus.Xime`
//! - 在 `/org/freedesktop/IBus/Factory` 暴露 `org.freedesktop.IBus.Factory`
//! - ibus-daemon 读到 component XML 后按需 exec 本进程，再向这个 Factory 要引擎
//! - 引擎对象落在 `/org/freedesktop/IBus/Engine/<n>`，实现 `org.freedesktop.IBus.Engine`
//! - 候选窗交给 IBus / gnome-shell 画：GNOME 不支持 `wlr-layer-shell`，
//!   自绘浮窗在 GNOME 上没有可靠落点，这也是这条路线唯一的功能让步
//!
//! **最容易踩的坑**：ibus-daemon 默认**不开在会话总线上**，而是自建一个私有
//! D-Bus 服务（例如 `unix:path=/run/user/1000/ibus/dbus-XXXX`），把地址写进
//! `~/.config/ibus/bus/<machine-id>-unix-<display>`，文件里是 `IBUS_ADDRESS=...`。
//! 客户端和引擎都必须按 libibus 的规则去解析这个地址；直接连
//! `DBUS_SESSION_BUS_ADDRESS` 会连到另一条总线，daemon 永远看不到引擎，
//! 表现为 `ibus engine xime` 卡 15 秒后报 `Set global engine failed:
//! Timeout was reached`，而引擎进程自己还活得好好的。
//!
//! 协议依据（ibus 1.5.34 源码，逐字段核对）：
//! - `src/ibusengine.c` / `src/ibusfactory.c` 的 introspection XML
//! - `src/ibusserializable.c`：对象序列化以 `s`(GType 名) 打头，后接 `a{sv}`
//! - `src/ibustext.c`：`(s a{sv} s v)` —— 文本 + 属性表
//! - `src/ibuslookuptable.c`：`(s a{sv} u u b b i av av)` —— 候选 + 标签

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use zbus::object_server::{ObjectServer, SignalEmitter};
use zbus::Variant as ZVariant;
use zbus::{Connection, ObjectPath, OwnedObjectPath};

use crate::en;
use crate::engine::Engine;
use crate::session::{
    handle_key, snapshot, CtxInner, Global, Outcome, IBUS_ORIENTATION_HORIZONTAL, PAGE_SIZE,
};
use crate::zh::Variant;

/// 组件名 = 总线名。ibus-daemon 按 component 的 `<name>` 推导引擎进程的
/// 总线名，所以这里必须与 component XML 的 `<name>` 完全一致。
const BUS_NAME: &str = "org.freedesktop.IBus.Xime";

const FACTORY_PATH: &str = "/org/freedesktop/IBus/Factory";
const ENGINE_PATH_PREFIX: &str = "/org/freedesktop/IBus/Engine";

/// CreateEngine 的参数：component XML 里 `<engines><engine><name>` 的值
const ENGINE_NAME: &str = "xime";

/// 允许用环境变量临时顶替总线名。只在排查「ibus-daemon 认不到引擎」时用：
/// 把 xime 挂到别的 component 名下，就能判断问题出在握手协议还是 component 定义。
fn bus_name() -> String {
    std::env::var("XIME_IBUS_BUS_NAME").unwrap_or_else(|_| BUS_NAME.to_string())
}

/// X11 modifier mask 里的「按键释放」位（IBus 与 fcitx 用同一套）
const RELEASE_MASK: u32 = 1 << 30;

// ---------------------------------------------------------------------------
// IBus 可序列化对象的构造
//
// 这几个 variant 必须逐字节与 ibus 的 serialize 顺序一致：客户端（gtk/qt 的
// ibus 模块、gnome-shell 的 panel）是按位置反序列化的，多一个少一个字段都会
// 让候选窗整个不出来。
// ---------------------------------------------------------------------------

/// `IBusAttrList`：`(s "IBusAttrList", a{sv} {}, av [])`
fn attr_list() -> ZVariant<'static> {
    ZVariant::new((
        "IBusAttrList",
        HashMap::<String, ZVariant<'static>>::new(),
        Vec::<ZVariant<'static>>::new(),
    ))
}

/// `IBusPropList`：`(s "IBusPropList", a{sv} {}, av props)`
fn ibus_prop_list(props: Vec<ZVariant<'static>>) -> ZVariant<'static> {
    ZVariant::new((
        "IBusPropList",
        HashMap::<String, ZVariant<'static>>::new(),
        props,
    ))
}

/// `IBusProperty`（字段顺序对应上游 `ibus/src/ibusproperty.c` 的 serialize）：
/// `(s type, a{sv} attrs, s key, u prop_type, v label, s icon, v tooltip,
///   b sensitive, b visible, u state, v subprops, v symbol)`
fn ibus_property(key: &str, label: &str, tooltip: &str) -> ZVariant<'static> {
    ZVariant::new((
        "IBusProperty",
        HashMap::<String, ZVariant<'static>>::new(),
        key.to_string(),
        0u32,
        ibus_text(label),
        String::new(),
        ibus_text(tooltip),
        true,
        true,
        0u32,
        ibus_prop_list(Vec::new()),
        ibus_text(""),
    ))
}

/// 引擎属性列表：GNOME 顶栏 `zh` 下拉菜单里的操作项。
fn build_engine_properties(has_fcitx5: bool) -> ZVariant<'static> {
    let mut props = vec![ibus_property(
        "xime.settings",
        "xime 设置…",
        "打开 xime 设置窗口",
    )];
    if has_fcitx5 {
        props.push(ibus_property(
            "xime.switch.fcitx5",
            "切换到 fcitx5",
            "停用 xime 并切换回 fcitx5",
        ));
    }
    ibus_prop_list(props)
}

fn is_executable_file(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path)
        .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

/// 系统是否安装了 fcitx5（决定顶栏菜单是否显示「切换到 fcitx5」）。
pub(crate) fn fcitx5_installed() -> bool {
    for p in ["/usr/bin/fcitx5", "/usr/local/bin/fcitx5"] {
        if is_executable_file(Path::new(p)) {
            return true;
        }
    }
    if let Some(path) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path) {
            if is_executable_file(&dir.join("fcitx5")) {
                return true;
            }
        }
    }
    false
}

fn xime_bin_path() -> PathBuf {
    if let Ok(exe) = std::env::current_exe() {
        if is_executable_file(&exe) {
            return exe;
        }
    }
    PathBuf::from("/usr/bin/xime")
}

fn xime_switch_bin_path() -> Option<PathBuf> {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let p = dir.join("xime-switch");
            if is_executable_file(&p) {
                return Some(p);
            }
        }
    }
    for p in ["/usr/bin/xime-switch", "/usr/local/bin/xime-switch"] {
        let p = PathBuf::from(p);
        if is_executable_file(&p) {
            return Some(p);
        }
    }
    if let Some(path) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path) {
            let p = dir.join("xime-switch");
            if is_executable_file(&p) {
                return Some(p);
            }
        }
    }
    None
}

/// 拉起一个与当前进程不同 cgroup 的后台进程。
///
/// `xime --ibus` 运行在 `org.freedesktop.IBus.session.GNOME.service` 的 cgroup 里，
/// 直接 spawn 的 `xime-switch fcitx5` 会继承同一 cgroup，随后它 `systemctl stop`
/// IBus 单元时会被 systemd 连带杀掉。优先用 `systemd-run --user` 放进独立瞬态
/// 单元；`KillMode=process` 保证瞬态单元的主脚本退出后不会清理它拉起的
/// `fcitx5 -d` 后台进程。`systemd-run` 不可用或执行失败时回退直接 spawn。
fn spawn_detached_outside_cgroup(program: &Path, args: &[&str]) -> std::io::Result<()> {
    let via_systemd_run = Command::new("systemd-run")
        .args([
            "--user",
            "--collect",
            "--no-block",
            "--quiet",
            "--property=KillMode=process",
            "--",
        ])
        .arg(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    if matches!(via_systemd_run, Ok(status) if status.success()) {
        return Ok(());
    }
    Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(|_| ())
}

/// `IBusText`：`(s "IBusText", a{sv} {}, s 文本, v 属性表)`
fn ibus_text(text: &str) -> ZVariant<'static> {
    ZVariant::new((
        "IBusText",
        HashMap::<String, ZVariant<'static>>::new(),
        text.to_string(),
        attr_list(),
    ))
}

/// `IBusLookupTable`：
/// `(s, a{sv} {}, u 每页条数, u 光标位置, b 光标可见, b 循环, i 排列方向, av 候选, av 标签)`
fn lookup_table(cands: &[String], cursor: u32) -> ZVariant<'static> {
    let candidates: Vec<ZVariant<'static>> = cands.iter().map(|c| ibus_text(c)).collect();
    // 标签留空：gnome-shell 会用数字自动编号，和「数字键 1-9 选词」对得上
    let labels: Vec<ZVariant<'static>> = Vec::new();
    ZVariant::new((
        "IBusLookupTable",
        HashMap::<String, ZVariant<'static>>::new(),
        PAGE_SIZE as u32,
        cursor,
        true,
        true,
        IBUS_ORIENTATION_HORIZONTAL,
        candidates,
        labels,
    ))
}

// ---------------------------------------------------------------------------
// 引擎对象
// ---------------------------------------------------------------------------

struct IbusEngine {
    /// 自己的对象路径，发信号时要带
    path: String,
    global: Arc<Global>,
    inner: Mutex<CtxInner>,
    /// `[apps]` 规则。IBus 协议本身不带应用名，靠 `app_name` 从别处取
    /// （GNOME 上是 Shell 扩展推送），取到之后按这套规则定首次默认值。
    apps: Vec<crate::config::AppRule>,
    /// 是否已经成功发过 RegisterProperties（focus_in 时兜底补发一次）。
    props_sent: AtomicBool,
}

impl IbusEngine {
    fn new(path: String, global: Arc<Global>, variant: Variant) -> IbusEngine {
        let mut engine = Engine::new();
        engine.set_variant(variant);
        IbusEngine {
            path,
            global,
            props_sent: AtomicBool::new(false),
            inner: Mutex::new(CtxInner {
                engine,
                en: en::EnEngine::new(),
                page: 0,
                focused: false,
                sensitive: false,
                shift_pending: false,
                last_consumed: false,
                // IBus 的候选窗由面板进程画，不需要光标矩形
                cursor: None,
                // IBus 协议自身不提供应用名；真正的值在 focus_in 时经
                // app_name 解析后填入（见 IbusEngine::focus_in）
                chinese_override: None,
                program: None,
            }),
            apps: crate::config::Settings::load().apps,
        }
    }

    /// 把一次按键的产物翻译成 IBus 信号。
    ///
    /// 顺序有讲究：先提交、再更新预编辑、最后更新候选表。反过来的话，
    /// gnome-shell 会先看到候选表变空、再看到提交，候选窗会闪一下。
    async fn publish(&self, conn: &Connection, out: &Outcome) -> zbus::Result<()> {
        let emitter = match SignalEmitter::new(conn, self.path.as_str()) {
            Ok(e) => e,
            Err(_) => return Ok(()),
        };

        if let Some(text) = &out.commit {
            self.global.log(&format!("CommitText({text})"));
            IbusEngine::commit_text(&emitter, ibus_text(text)).await?;
        }

        if let Some(ui) = &out.ui {
            let show_preedit = !ui.preedit.is_empty();
            IbusEngine::update_preedit_text(
                &emitter,
                ibus_text(&ui.preedit),
                ui.preedit.chars().count() as u32,
                show_preedit,
                0,
            )
            .await?;

            let show_table = !ui.cands.is_empty();
            IbusEngine::update_lookup_table(
                &emitter,
                lookup_table(&ui.cands, ui.sel as u32),
                show_table,
            )
            .await?;
        }

        Ok(())
    }

    async fn send_engine_properties(&self, conn: &Connection) -> zbus::Result<()> {
        let emitter = SignalEmitter::new(conn, self.path.as_str())?;
        let props = build_engine_properties(fcitx5_installed());
        IbusEngine::register_properties(&emitter, props).await?;
        self.props_sent.store(true, Ordering::Release);
        Ok(())
    }

    /// 翻页：IBus 既可能在 ProcessKeyEvent 里送 `-`/`=`，也可能直接调
    /// PageUp/PageDown 方法（面板上的箭头就会走这条），两边都要认。
    async fn flip_page(&self, conn: &Connection, forward: bool) -> zbus::Result<()> {
        let out = {
            let mut st = match self.inner.lock() {
                Ok(s) => s,
                Err(_) => return Ok(()),
            };
            let total = st.engine.cands.len();
            if forward {
                if (st.page + 1) * PAGE_SIZE < total {
                    st.page += 1;
                }
            } else {
                st.page = st.page.saturating_sub(1);
            }
            Outcome {
                consumed: true,
                commit: None,
                ui: Some(snapshot(&st)),
            }
        };
        self.publish(conn, &out).await
    }
}

#[zbus::interface(name = "org.freedesktop.IBus.Engine")]
impl IbusEngine {
    // ---- 信号 ----

    /// 提交文本。参数是 `v`（IBusText），不是裸字符串。
    #[zbus(signal)]
    async fn commit_text(emitter: &SignalEmitter<'_>, text: ZVariant<'_>) -> zbus::Result<()>;

    /// 预编辑：`(v 文本, u 光标, b 是否显示, u 模式)`
    #[zbus(signal)]
    async fn update_preedit_text(
        emitter: &SignalEmitter<'_>,
        text: ZVariant<'_>,
        cursor_pos: u32,
        visible: bool,
        mode: u32,
    ) -> zbus::Result<()>;

    /// 候选表：`(v 表, b 是否显示)`
    #[zbus(signal)]
    async fn update_lookup_table(
        emitter: &SignalEmitter<'_>,
        table: ZVariant<'_>,
        visible: bool,
    ) -> zbus::Result<()>;

    /// 注册引擎属性列表（GNOME 顶栏 zh 菜单的操作项）。
    #[zbus(signal)]
    async fn register_properties(
        emitter: &SignalEmitter<'_>,
        props: ZVariant<'_>,
    ) -> zbus::Result<()>;

    // ---- 方法 ----

    /// 核心入口。返回 true 表示这个键被输入法吃掉，不再交给应用。
    async fn process_key_event(
        &self,
        keyval: u32,
        _keycode: u32,
        state: u32,
        #[zbus(connection)] conn: &Connection,
    ) -> zbus::fdo::Result<bool> {
        let release = (state & RELEASE_MASK) != 0;
        self.global.log(&format!(
            "ProcessKeyEvent keyval=0x{keyval:x} state=0x{state:x} release={release}"
        ));
        let (out, toggled, rect) = {
            let mut st = match self.inner.lock() {
                Ok(s) => s,
                Err(_) => return Ok(false),
            };
            let mut out = handle_key(&self.global, &mut st, keyval, state, release);
            // Shift 单击切换中英。判定与动作都收在 session 里、与 DBus 前端共用：
            // 这段以前只写在 fcitx_dbus 里，IBus 漏了，于是 GNOME 下按 Shift
            // 永远停在中文，用户只能靠 Ctrl+Space。
            let mut toggled = false;
            let mut rect = None;
            if crate::session::shift_click(&mut st, keyval, release) {
                let (leftover, r) = crate::session::toggle_keep_leftover(&self.global, &mut st);
                toggled = true;
                rect = r;
                if let Some(text) = leftover {
                    // 残串按时间在前，和本次提交合并成一次 CommitText：
                    // 中间穿插别的信号，客户端可能挪光标
                    out.commit = Some(match out.commit.take() {
                        Some(t) => format!("{text}{t}"),
                        None => text,
                    });
                }
                // 残串已经上屏，旧候选不该再挂着
                out.ui = Some(crate::session::Snapshot::empty());
            }
            (out, toggled, rect)
        };
        if toggled {
            // 锁外弹提示：flash_mode 要拿 Global 的锁，还会起一条 900 ms 的收回线程
            self.global.flash_mode(rect);
        }
        if let Err(e) = self.publish(conn, &out).await {
            eprintln!("xime-ibus: 发送信号失败: {e}");
        }
        Ok(out.consumed)
    }

    async fn focus_in(&self, #[zbus(connection)] conn: &Connection) -> zbus::fdo::Result<()> {
        self.global.log("FocusIn");
        if !self.props_sent.load(Ordering::Acquire) {
            if let Err(e) = self.send_engine_properties(conn).await {
                self.global.log(&format!("发送属性列表失败: {e}"));
            }
        }
        // IBus 协议不带应用名，但 GNOME 的 Shell 扩展会把焦点应用推到
        // org.xime.Focus。聚焦时解析一次，套用与 fcitx5 / Wayland 前端完全
        // 一致的顺序：记忆 > [apps] 规则 > 全局。拿不到就清掉覆盖跟随全局。
        let program = crate::app_name::current();
        let ov = program.as_deref().and_then(|p| {
            crate::app_mode::get(p).or_else(|| crate::config::match_app(&self.apps, p))
        });
        if let Some(p) = &program {
            self.global.log(&format!("焦点应用 {p}"));
        }
        self.global.set_active_override(ov);
        if let Ok(mut st) = self.inner.lock() {
            st.focused = true;
            st.program = program;
            st.chinese_override = ov;
        }
        self.global.sync_shared();
        Ok(())
    }

    async fn focus_out(&self) -> zbus::fdo::Result<()> {
        self.global.log("FocusOut");
        self.global.set_active_override(None);
        if let Ok(mut st) = self.inner.lock() {
            st.focused = false;
            st.reset_all();
        }
        Ok(())
    }

    /// ibus-daemon 在切换引擎 / 失焦时会调，必须清干净，
    /// 否则下次聚焦还挂着上次的拼音串
    async fn reset(&self) -> zbus::fdo::Result<()> {
        self.global.log("Reset");
        if let Ok(mut st) = self.inner.lock() {
            st.reset_all();
        }
        Ok(())
    }

    async fn enable(&self, #[zbus(connection)] conn: &Connection) -> zbus::fdo::Result<()> {
        self.global.log("Enable");
        if let Err(e) = self.send_engine_properties(conn).await {
            self.global.log(&format!("发送属性列表失败: {e}"));
        }
        Ok(())
    }

    async fn disable(&self) -> zbus::fdo::Result<()> {
        self.global.log("Disable");
        if let Ok(mut st) = self.inner.lock() {
            st.reset_all();
        }
        Ok(())
    }

    /// 能力位。IBus 没有「密码框」位，密码框靠 ContentType 判定；
    /// 这里先只记录，全键透传由 `CtxInner::sensitive` 负责。
    async fn set_capabilities(&self, caps: u32) -> zbus::fdo::Result<()> {
        self.global.log(&format!("SetCapabilities caps=0x{caps:x}"));
        Ok(())
    }

    /// 光标位置：GNOME 下候选窗由 gnome-shell 定位，这个信息用不上，
    /// 但必须应答，否则 daemon 会认为引擎卡死
    async fn set_cursor_location(
        &self,
        _x: i32,
        _y: i32,
        _w: i32,
        _h: i32,
    ) -> zbus::fdo::Result<()> {
        self.global.log("SetCursorLocation");
        Ok(())
    }

    async fn page_up(&self, #[zbus(connection)] conn: &Connection) -> zbus::fdo::Result<()> {
        let _ = self.flip_page(conn, false).await;
        Ok(())
    }

    async fn page_down(&self, #[zbus(connection)] conn: &Connection) -> zbus::fdo::Result<()> {
        let _ = self.flip_page(conn, true).await;
        Ok(())
    }

    async fn cursor_up(&self, #[zbus(connection)] conn: &Connection) -> zbus::fdo::Result<()> {
        let _ = self.flip_page(conn, false).await;
        Ok(())
    }

    async fn cursor_down(&self, #[zbus(connection)] conn: &Connection) -> zbus::fdo::Result<()> {
        let _ = self.flip_page(conn, true).await;
        Ok(())
    }

    async fn property_activate(&self, name: &str, _state: u32) -> zbus::fdo::Result<()> {
        match name {
            "xime.settings" => {
                let bin = xime_bin_path();
                match spawn_detached_outside_cgroup(&bin, &["--settings"]) {
                    Ok(_) => self.global.log("顶栏菜单：拉起设置窗口"),
                    Err(e) => self
                        .global
                        .log(&format!("拉起设置窗口失败（{}）: {e}", bin.display())),
                }
            }
            "xime.switch.fcitx5" => match xime_switch_bin_path() {
                Some(bin) => match spawn_detached_outside_cgroup(&bin, &["fcitx5"]) {
                    Ok(_) => self.global.log("顶栏菜单：切换到 fcitx5"),
                    Err(e) => self
                        .global
                        .log(&format!("切换到 fcitx5 失败（{}）: {e}", bin.display())),
                },
                None => self.global.log("找不到 xime-switch，无法切换到 fcitx5"),
            },
            other => self.global.log(&format!("未处理的属性操作: {other}")),
        }
        Ok(())
    }

    async fn property_show(&self, _name: &str) -> zbus::fdo::Result<()> {
        Ok(())
    }

    async fn property_hide(&self, _name: &str) -> zbus::fdo::Result<()> {
        Ok(())
    }

    async fn candidate_clicked(
        &self,
        _index: u32,
        _button: u32,
        _state: u32,
    ) -> zbus::fdo::Result<()> {
        Ok(())
    }

    async fn set_surrounding_text(
        &self,
        _text: ZVariant<'_>,
        _cursor_pos: u32,
        _anchor_pos: u32,
    ) -> zbus::fdo::Result<()> {
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// 工厂对象
// ---------------------------------------------------------------------------

struct IbusFactory {
    global: Arc<Global>,
    next_id: Mutex<u32>,
}

#[zbus::interface(name = "org.freedesktop.IBus.Factory")]
impl IbusFactory {
    /// ibus-daemon 每需要一个输入上下文就来要一个引擎对象。
    /// 返回的是对象路径，不是对象本身。
    async fn create_engine(
        &self,
        name: &str,
        #[zbus(object_server)] server: &ObjectServer,
    ) -> zbus::fdo::Result<OwnedObjectPath> {
        self.global
            .log(&format!("Factory.CreateEngine(name=\"{name}\")"));
        if name != ENGINE_NAME {
            return Err(zbus::fdo::Error::InvalidArgs(format!(
                "xime 只提供 {ENGINE_NAME} 引擎，收到 {name}"
            )));
        }

        let id = {
            let mut n = match self.next_id.lock() {
                Ok(n) => n,
                Err(_) => return Err(zbus::fdo::Error::Failed("id 锁损坏".into())),
            };
            *n += 1;
            *n
        };
        let path = format!("{ENGINE_PATH_PREFIX}/{id}");

        let variant = self.global.variant();
        let engine = IbusEngine::new(path.clone(), self.global.clone(), variant);
        if let Err(e) = server.at(path.as_str(), engine).await {
            return Err(zbus::fdo::Error::Failed(format!("注册引擎对象失败: {e}")));
        }
        self.global.log(&format!("创建引擎对象 {path}"));

        ObjectPath::try_from(path)
            .map(OwnedObjectPath::from)
            .map_err(|e| zbus::fdo::Error::Failed(format!("对象路径非法: {e}")))
    }
}

// ---------------------------------------------------------------------------
// ibus-daemon 地址解析
//
// 顺序与 libibus 的 ibus_get_address() 一致：
//   1. $IBUS_ADDRESS
//   2. $IBUS_ADDRESS_FILE 指向的文件
//   3. ~/.config/ibus/bus/<machine-id>-unix-<display>
//   4. 兜底：扫上面那个目录，取 daemon 还活着且最新的一个
// ---------------------------------------------------------------------------

/// `~/.config/ibus/bus`（遵循 XDG_CONFIG_HOME）
fn bus_dir() -> PathBuf {
    let base = std::env::var("XDG_CONFIG_HOME")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var("HOME")
                .ok()
                .filter(|s| !s.trim().is_empty())
                .map(|h| PathBuf::from(h).join(".config"))
        })
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    base.join("ibus").join("bus")
}

/// 机器标识：libibus 优先读 `/var/lib/dbus/machine-id`，再退到 `/etc/machine-id`
fn machine_id() -> Option<String> {
    for p in ["/var/lib/dbus/machine-id", "/etc/machine-id"] {
        if let Ok(s) = std::fs::read_to_string(p) {
            let s = s.trim().to_string();
            if !s.is_empty() {
                return Some(s);
            }
        }
    }
    None
}

/// 地址文件后缀里的 display 部分，与 libibus `ibus/src/ibusshare.c` 对齐：
/// - Wayland 优先：`WAYLAND_DISPLAY=wayland-0` → `wayland-0`
/// - 回退 X11：`DISPLAY=:0` / `:0.0` → `0`，`localhost:10.0` → `10`
/// - 两者都没设时 libibus 也按 `wayland-0` 算
fn display_suffix_from(wayland_display: Option<&str>, x_display: Option<&str>) -> String {
    if let Some(w) = wayland_display {
        let w = w.trim();
        if !w.is_empty() {
            // WAYLAND_DISPLAY 可能是绝对路径（/run/user/1000/wayland-0），只取 basename
            let base = w.rsplit('/').next().unwrap_or(w);
            if !base.is_empty() {
                return base.to_string();
            }
        }
    }
    if let Some(d) = x_display {
        let d = d.trim();
        if !d.is_empty() {
            let after_colon = match d.rfind(':') {
                Some(i) => &d[i + 1..],
                None => d,
            };
            let screen = after_colon.split('.').next().unwrap_or(after_colon);
            if !screen.is_empty() {
                return screen.to_string();
            }
        }
    }
    "wayland-0".to_string()
}

fn display_suffix() -> String {
    let wayland = std::env::var("WAYLAND_DISPLAY").ok();
    let x11 = std::env::var("DISPLAY").ok();
    display_suffix_from(wayland.as_deref(), x11.as_deref())
}

/// `~/.config/ibus/bus` 下单个地址文件的结构化内容
#[derive(Debug, Default, PartialEq, Eq)]
struct BusFileInfo {
    address: Option<String>,
    pid: Option<u32>,
    is_fcitx_hijack: bool,
}

fn parse_bus_file(text: &str) -> BusFileInfo {
    let mut info = BusFileInfo::default();
    for line in text.lines() {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix("IBUS_ADDRESS=") {
            let rest = rest.trim();
            if !rest.is_empty() {
                info.address = Some(rest.to_string());
            }
        } else if let Some(rest) = line.strip_prefix("IBUS_DAEMON_PID=") {
            if let Ok(pid) = rest.trim().parse::<u32>() {
                info.pid = Some(pid);
            }
        }
    }
    info.is_fcitx_hijack = info
        .address
        .as_deref()
        .map(|a| a.contains("fcitx_random_string"))
        .unwrap_or(false);
    info
}

enum BusFileVerdict {
    Usable(String),
    /// fcitx5 的 ibusfrontend 写下的伪造地址（且 daemon 还活着）
    LiveFcitxHijack,
    Skip,
}

/// 校验一个地址文件是否可用。
///
/// - `require_pid`：目录里的默认文件/扫描文件必须带存活的 `IBUS_DAEMON_PID`
///   （与 libibus 一致）；`$IBUS_ADDRESS_FILE` 允许没有 PID；
/// - 含 `fcitx_random_string` 一律不得采纳（存活时报告为 fcitx5 劫持）；
/// - 地址必须能被 zbus 解析。
fn judge_bus_file(
    info: &BusFileInfo,
    require_pid: bool,
    is_pid_alive: &dyn Fn(u32) -> bool,
) -> BusFileVerdict {
    if let Some(pid) = info.pid {
        if !is_pid_alive(pid) {
            return BusFileVerdict::Skip;
        }
    } else if require_pid {
        return BusFileVerdict::Skip;
    }
    if info.is_fcitx_hijack {
        return BusFileVerdict::LiveFcitxHijack;
    }
    if let Some(addr) = info.address.as_deref() {
        if zbus::Address::from_str(addr).is_ok() {
            return BusFileVerdict::Usable(addr.to_string());
        }
    }
    BusFileVerdict::Skip
}

fn pid_exists(pid: u32) -> bool {
    Path::new(&format!("/proc/{pid}")).exists()
}

const FCITX_HIJACK_HINT: &str = "检测到 fcitx5 正在接管 IBus（org.freedesktop.IBus），真 ibus-daemon 未运行；请运行 xime-switch xime（或停用 fcitx5 后重启 org.freedesktop.IBus.session.GNOME.service）";

/// 兜底：目录里挑一个 daemon 还在跑、非 fcitx5 伪造、zbus 可解析、且修改时间最新的
/// 地址文件。返回 `(可用地址, 是否见到存活的 fcitx5 劫持文件)`。
fn newest_live_address(dir: &Path, is_pid_alive: &dyn Fn(u32) -> bool) -> (Option<String>, bool) {
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(_) => return (None, false),
    };
    let mut best: Option<(SystemTime, String)> = None;
    let mut saw_live_fcitx_hijack = false;
    for entry in entries.flatten() {
        let path = entry.path();
        let text = match std::fs::read_to_string(&path) {
            Ok(t) => t,
            Err(_) => continue,
        };
        let info = parse_bus_file(&text);
        let addr = match judge_bus_file(&info, true, is_pid_alive) {
            BusFileVerdict::Usable(a) => a,
            BusFileVerdict::LiveFcitxHijack => {
                saw_live_fcitx_hijack = true;
                continue;
            }
            BusFileVerdict::Skip => continue,
        };
        let mtime = entry
            .metadata()
            .and_then(|m| m.modified())
            .unwrap_or(SystemTime::UNIX_EPOCH);
        if best.as_ref().map(|(t, _)| mtime > *t).unwrap_or(true) {
            best = Some((mtime, addr));
        }
    }
    (best.map(|(_, a)| a), saw_live_fcitx_hijack)
}

#[allow(clippy::too_many_arguments)]
fn resolve_address_from(
    env_address: Option<&str>,
    env_address_file: Option<&str>,
    dir: &Path,
    machine_id: Option<&str>,
    suffix: &str,
    is_pid_alive: &dyn Fn(u32) -> bool,
) -> Result<String, String> {
    if let Some(a) = env_address {
        let a = a.trim();
        if !a.is_empty() {
            if a.contains("fcitx_random_string") {
                return Err(FCITX_HIJACK_HINT.to_string());
            }
            if let Err(e) = zbus::Address::from_str(a) {
                return Err(format!("$IBUS_ADDRESS 不是合法的 D-Bus 地址（{a}）: {e}"));
            }
            return Ok(a.to_string());
        }
    }

    let mut saw_live_fcitx_hijack = false;

    if let Some(f) = env_address_file {
        let f = f.trim();
        if !f.is_empty() {
            if let Ok(text) = std::fs::read_to_string(f) {
                let info = parse_bus_file(&text);
                match judge_bus_file(&info, false, is_pid_alive) {
                    BusFileVerdict::Usable(a) => return Ok(a),
                    BusFileVerdict::LiveFcitxHijack => saw_live_fcitx_hijack = true,
                    BusFileVerdict::Skip => {}
                }
            }
        }
    }

    if let Some(mid) = machine_id {
        let p = dir.join(format!("{mid}-unix-{suffix}"));
        if let Ok(text) = std::fs::read_to_string(&p) {
            let info = parse_bus_file(&text);
            match judge_bus_file(&info, true, is_pid_alive) {
                BusFileVerdict::Usable(a) => return Ok(a),
                BusFileVerdict::LiveFcitxHijack => saw_live_fcitx_hijack = true,
                BusFileVerdict::Skip => {}
            }
        }
    }

    let (fallback, scan_hijack) = newest_live_address(dir, is_pid_alive);
    if scan_hijack {
        saw_live_fcitx_hijack = true;
    }
    if let Some(a) = fallback {
        return Ok(a);
    }

    if saw_live_fcitx_hijack {
        return Err(FCITX_HIJACK_HINT.to_string());
    }

    Err(format!(
        "找不到活着的 ibus-daemon 地址（已查 $IBUS_ADDRESS、$IBUS_ADDRESS_FILE 与 {}）。请检查 org.freedesktop.IBus.session.GNOME.service（systemctl --user status org.freedesktop.IBus.session.GNOME.service），或运行 ibus-daemon -drx --panel=disable",
        dir.display()
    ))
}

fn resolve_address() -> Result<String, String> {
    let env_address = std::env::var("IBUS_ADDRESS").ok();
    let env_address_file = std::env::var("IBUS_ADDRESS_FILE").ok();
    let dir = bus_dir();
    let mid = machine_id();
    let suffix = display_suffix();
    resolve_address_from(
        env_address.as_deref(),
        env_address_file.as_deref(),
        &dir,
        mid.as_deref(),
        &suffix,
        &|pid| pid_exists(pid),
    )
}

/// 解析地址，并给 daemon 一点启动时间。
/// 手动执行 `xime --ibus`（daemon 还没起来）时也能等到地址文件出现。
fn wait_for_address(global: &Arc<Global>) -> Result<String, String> {
    let mut last = String::new();
    for attempt in 0..25 {
        match resolve_address() {
            Ok(a) => return Ok(a),
            Err(e) => last = e,
        }
        if attempt == 0 {
            global.log(&format!("{last}，最多重试 5 秒"));
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    Err(last)
}

// ---------------------------------------------------------------------------
// 入口
// ---------------------------------------------------------------------------

/// 以 IBus 引擎身份运行。需要 ibus-daemon 在跑（GNOME 默认就有）。
pub fn run(variant: Variant, verbose: bool) -> Result<(), String> {
    let global = Global::new(variant, verbose, "xime-ibus");
    // GNOME 上拿不到应用名的唯一出路是 Shell 扩展推送，所以这个服务是
    // 「按应用分默认中英」的前置条件；拿不到总线名（另一个前端在服务）时静默跳过
    crate::app_name::start_service(verbose);
    let factory = IbusFactory {
        global: global.clone(),
        next_id: Mutex::new(0),
    };
    let name = bus_name();

    // 地址解析是纯文件 IO，放在进 async 之前，省得在主循环里睡
    let address = wait_for_address(&global)?;

    zbus::block_on(async move {
        let parsed = zbus::Address::from_str(&address)
            .map_err(|e| format!("IBus 地址无法解析（{address}）: {e}"))?;
        let conn = zbus::connection::Builder::address(parsed)
            .name(name.clone())
            .serve_at(FACTORY_PATH, factory)
            .build()
            .await
            .map_err(|e| {
                format!("连接 {address} 或以 {name} 注册失败（可能有另一个 xime --ibus 在跑）: {e}")
            })?;

        eprintln!(
            "xime-ibus: 已接管 {name}（总线 {address}），Factory 就绪于 {FACTORY_PATH}，等待 ibus-daemon 调用 CreateEngine"
        );
        let _ = &conn;

        // 常驻：所有工作都在 D-Bus 回调里，主线程无事可做
        futures_lite::future::pending::<()>().await;
        Ok::<(), String>(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// IBus 的 orientation 只有 0 才让 gnome-shell 横排；2 是「交给系统默认」，
    /// gnome-shell 会给一列。这个值跨协议、写错不会编译失败，只能靠测试守住。
    #[test]
    fn lookup_table_says_horizontal() {
        let cands = vec!["你好".to_string(), "尼".to_string()];
        let table = lookup_table(&cands, 0);
        type Table = (
            String,
            HashMap<String, ZVariant<'static>>,
            u32,
            u32,
            bool,
            bool,
            i32,
            Vec<ZVariant<'static>>,
            Vec<ZVariant<'static>>,
        );
        let t: Table = table
            .downcast()
            .expect("IBusLookupTable 的结构应与 ibuslookuptable.c 的序列化签名一致");
        assert_eq!(
            t.6, 0,
            "orientation 必须是 0（水平）；2 会让 gnome-shell 排成一列"
        );
        assert_eq!(t.2, PAGE_SIZE as u32, "每页条数得与数字键 1-9 对上");
        assert_eq!(t.7.len(), 2);
    }

    fn test_bus_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "xime-ibus-test-{}-{}-{}",
            std::process::id(),
            tag,
            nanos
        ));
        std::fs::create_dir_all(&dir).expect("create temp bus dir");
        dir
    }

    #[test]
    fn display_suffix_prefers_wayland_over_x11() {
        assert_eq!(
            display_suffix_from(Some("wayland-0"), Some(":0")),
            "wayland-0"
        );
        assert_eq!(
            display_suffix_from(Some("/run/user/1000/wayland-1"), Some(":0")),
            "wayland-1"
        );
    }

    #[test]
    fn display_suffix_falls_back_to_x11_display() {
        assert_eq!(display_suffix_from(None, Some(":0")), "0");
        assert_eq!(display_suffix_from(Some("  "), Some(":0.0")), "0");
        assert_eq!(display_suffix_from(None, Some("localhost:10.0")), "10");
        assert_eq!(display_suffix_from(None, None), "wayland-0");
    }

    #[test]
    fn resolve_address_skips_stale_unix0_and_picks_live_wayland0() {
        let dir = test_bus_dir("stale-unix0");
        let mid = "8b524add756d4e48b071d5de048b54df";
        let live_addr = "unix:path=/home/skyitachi/.cache/ibus/dbus-3ycAd9dE,guid=4197c0946311456432dca27f6b2945e1";
        std::fs::write(
            dir.join(format!("{mid}-unix-0")),
            "IBUS_ADDRESS=unix:path=/run/user/1000/bus,fcitx_random_string=41b830c3effa40a3ab3ee769ebb41202\nIBUS_DAEMON_PID=10794\n",
        )
        .unwrap();
        std::fs::write(
            dir.join(format!("{mid}-unix-wayland-0")),
            format!(
                "# This file is created by ibus-daemon\nIBUS_ADDRESS={live_addr}\nIBUS_DAEMON_PID=10821\n"
            ),
        )
        .unwrap();
        let alive = |pid: u32| pid == 10821;
        // 即使 display 后缀算成 "0"，也必须跳过死 PID 的残留伪造文件，回退到活的 wayland-0
        let got = resolve_address_from(None, None, &dir, Some(mid), "0", &alive);
        assert_eq!(got.unwrap(), live_addr);
        let got_direct = resolve_address_from(None, None, &dir, Some(mid), "wayland-0", &alive);
        assert_eq!(got_direct.unwrap(), live_addr);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolve_address_reports_live_fcitx_hijack() {
        let dir = test_bus_dir("live-hijack");
        let mid = "8b524add756d4e48b071d5de048b54df";
        std::fs::write(
            dir.join(format!("{mid}-unix-wayland-0")),
            "IBUS_ADDRESS=unix:path=/run/user/1000/bus,fcitx_random_string=9d7f657a1abb4ee8aa76d99aa34f47ac\nIBUS_DAEMON_PID=10422\n",
        )
        .unwrap();
        let alive = |pid: u32| pid == 10422;
        let err = resolve_address_from(None, None, &dir, Some(mid), "wayland-0", &alive)
            .expect_err("live fcitx hijack must not be adopted");
        assert!(
            err.contains("检测到 fcitx5 正在接管 IBus"),
            "unexpected error: {err}"
        );
        assert!(err.contains("xime-switch xime"), "unexpected error: {err}");

        let err_env = resolve_address_from(
            Some(
                "unix:path=/run/user/1000/bus,fcitx_random_string=9d7f657a1abb4ee8aa76d99aa34f47ac",
            ),
            None,
            &dir,
            Some(mid),
            "wayland-0",
            &alive,
        )
        .expect_err("env hijack must be rejected");
        assert!(err_env.contains("检测到 fcitx5 正在接管 IBus"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolve_address_skips_dead_pid_and_invalid_zbus_address() {
        let dir = test_bus_dir("dead-invalid");
        let mid = "8b524add756d4e48b071d5de048b54df";
        let valid_but_dead =
            "unix:path=/home/skyitachi/.cache/ibus/dbus-dead,guid=4197c0946311456432dca27f6b2945e1";
        std::fs::write(
            dir.join(format!("{mid}-unix-wayland-0")),
            format!("IBUS_ADDRESS={valid_but_dead}\nIBUS_DAEMON_PID=999999\n"),
        )
        .unwrap();
        let bad = "not a dbus address";
        std::fs::write(
            dir.join(format!("{mid}-unix-0")),
            format!("IBUS_ADDRESS={bad}\nIBUS_DAEMON_PID=12345\n"),
        )
        .unwrap();
        let alive = |pid: u32| pid == 12345;
        let err = resolve_address_from(None, None, &dir, Some(mid), "wayland-0", &alive)
            .expect_err("dead pid / invalid address must be skipped");
        assert!(err.contains("找不到活着"), "unexpected error: {err}");
        assert!(
            err.contains("ibus-daemon -drx --panel=disable"),
            "unexpected error: {err}"
        );

        let f = dir.join("env-address-file");
        std::fs::write(&f, format!("IBUS_ADDRESS={bad}\nIBUS_DAEMON_PID=12345\n")).unwrap();
        let err2 = resolve_address_from(
            None,
            Some(f.to_str().unwrap()),
            &dir,
            Some(mid),
            "wayland-0",
            &alive,
        )
        .expect_err("invalid env address file must be skipped");
        assert!(err2.contains("找不到活着"), "unexpected error: {err2}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn prop_list_serializes_settings_and_optional_fcitx5() {
        use zbus::OwnedVariant;
        type Text = (String, HashMap<String, OwnedVariant>, String, OwnedVariant);
        type PropList = (String, HashMap<String, OwnedVariant>, Vec<OwnedVariant>);
        type Prop = (
            String,
            HashMap<String, OwnedVariant>,
            String,
            u32,
            OwnedVariant,
            String,
            OwnedVariant,
            bool,
            bool,
            u32,
            OwnedVariant,
            OwnedVariant,
        );
        let downcast_text = |ov: OwnedVariant| -> Text {
            ZVariant::from(ov)
                .downcast()
                .expect("IBusText 结构必须与 ibus text 序列化签名一致")
        };
        let check_prop = |ov: OwnedVariant, key: &str, label: &str, tip: &str| {
            let p: Prop = ZVariant::from(ov)
                .downcast()
                .expect("IBusProperty 结构必须与 ibusproperty.c 的序列化签名一致");
            assert_eq!(p.0, "IBusProperty");
            assert_eq!(p.2, key);
            assert_eq!(p.3, 0, "IBUS_PROP_TYPE_NORMAL");
            let lbl = downcast_text(p.4);
            assert_eq!(lbl.0, "IBusText");
            assert_eq!(lbl.2, label);
            assert_eq!(p.5, "");
            let tip_t = downcast_text(p.6);
            assert_eq!(tip_t.0, "IBusText");
            assert_eq!(tip_t.2, tip);
            assert!(p.7 && p.8, "sensitive/visible 必须为 true");
            assert_eq!(p.9, 0);
            let sub: PropList = ZVariant::from(p.10)
                .downcast()
                .expect("subprops 应为 IBusPropList");
            assert_eq!(sub.0, "IBusPropList");
            assert!(sub.2.is_empty());
            let sym = downcast_text(p.11);
            assert_eq!(sym.0, "IBusText");
            assert_eq!(sym.2, "");
        };

        let without: PropList = build_engine_properties(false)
            .downcast()
            .expect("顶层应为 IBusPropList");
        assert_eq!(without.0, "IBusPropList");
        assert_eq!(without.2.len(), 1);
        check_prop(
            without.2.into_iter().next().unwrap(),
            "xime.settings",
            "xime 设置…",
            "打开 xime 设置窗口",
        );

        let with: PropList = build_engine_properties(true)
            .downcast()
            .expect("顶层应为 IBusPropList");
        assert_eq!(with.2.len(), 2);
        let mut it = with.2.into_iter();
        check_prop(
            it.next().unwrap(),
            "xime.settings",
            "xime 设置…",
            "打开 xime 设置窗口",
        );
        check_prop(
            it.next().unwrap(),
            "xime.switch.fcitx5",
            "切换到 fcitx5",
            "停用 xime 并切换回 fcitx5",
        );
    }
}
