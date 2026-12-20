//! 焦点应用名解析：跨桌面环境回答「现在是谁在收键盘」。
//!
//! 为什么非要有这一层：Wayland 的输入法协议（`zwp_input_method_v1/v2`）在
//! activate 时只告诉「有个输入框活了」，**不告诉是哪个应用**；IBus 协议同样
//! 没有这个字段。而「按应用分默认输入法」必须知道应用名。于是各桌面各有各的
//! 门路，能不能拿到、要不要额外装东西，差别很大：
//!
//! | 环境 | 来源 | 要额外安装吗 |
//! |------|------|--------------|
//! | KDE Wayland | KWin 脚本 `callDBus` 推给我们 | 要（`packaging/kwin`） |
//! | GNOME | Shell 扩展推给我们 | 要（`packaging/gnome`） |
//! | Hyprland | 与 `hyprctl activewindow` 同一个 IPC socket，直接问合成器 | 不要 |
//! | X11 / XWayland 会话 | `_NET_ACTIVE_WINDOW` → `WM_CLASS` | 不要 |
//! | 任意 DE 上带 fcitx5 模块的应用 | `CreateInputContext` 的 `program` | 不要（在 fcitx5 前端已实现） |
//!
//! 解析顺序：**推送优先**（合成器自己报的最准），其次 Hyprland，最后 X11。
//! 全都拿不到就返回 `None`，上层回退全局状态——**绝不猜**。
//!
//! 两条为什么不按「依次尝试」而是有优先级：
//! - 推送来自合成器内部，对 Wayland 原生窗口也准确，最可信。
//! - Hyprland 的 IPC 同样是合成器的回答，但只在该合成器下有效。
//! - X11 的 `_NET_ACTIVE_WINDOW` 在 **Wayland 会话里不可信**：它只被 XWayland
//!   窗口更新，焦点落在 Wayland 原生窗口上时它仍指向上一个 XWayland 窗口，
//!   照读会把 A 应用的规则套到 B 应用头上。所以 Wayland 会话下直接跳过 X11，
//!   宁可返回 `None` 跟随全局，也不给错答案。

use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

/// 推送服务的总线名 / 对象路径 / 接口名。KWin 脚本与 GNOME 扩展按这三个值回调。
pub const BUS_NAME: &str = "org.xime.Focus";
pub const OBJ_PATH: &str = "/Focus";
pub const IFACE: &str = "org.xime.Focus";

/// 应用名是从哪儿来的。`--app-name` 会打印出来，排障时能一眼看出走的是哪条路。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// 合成器 / Shell 扩展通过 D-Bus 推来的
    Push,
    /// 问 Hyprland 的 IPC socket 得到的
    Hyprland,
    /// 读 X11 的 `_NET_ACTIVE_WINDOW` 得到的
    X11,
}

impl Source {
    pub fn label(self) -> &'static str {
        match self {
            Source::Push => "推送",
            Source::Hyprland => "Hyprland",
            Source::X11 => "X11",
        }
    }
}

/// 应用名规整已下沉到 `xime_core::app_mode::normalize`：`app_mode` / `config`
/// 都要用它，而它们不能反向依赖带 D-Bus / X11 的外壳模块。这里保留 re-export，
/// 主包内既有调用点与单测零改动。
pub use crate::app_mode::normalize;

#[derive(Default)]
struct Cache {
    /// 最近一次推送来的应用名（推送优先，没有时效——每次切窗口都会覆盖）
    pushed: Option<String>,
    /// 最近一次解析结果，供 `--app-name` 展示
    last: Option<(String, Source)>,
    /// 焦点窗口**客户区**在屏幕上的左上角（逻辑像素）。
    ///
    /// fcitx5 的 `SetCursorRect` 给的是相对客户区的坐标，而 layer-shell 定位要的是
    /// 屏幕坐标。没有这份偏移，候选窗就会画到窗口装饰上方去——窗口越大偏得越明显，
    /// 在左上角的小窗里反而不容易看出来。
    win_pos: Option<(i32, i32)>,
    /// 上一次已经发布到 `xime-focus-window` 的值（包括 `None`）。
    /// 用来消除 KWin 每 2 秒保活推送时的无谓读盘比对。
    last_published: Option<Option<(i32, i32)>>,
}

/// 本进程是否成功持有 `org.xime.Focus`。
///
/// 持有时内存 `win_pos` 是权威真相，`window_offset()` 绝不能再回读
/// `xime-focus-window`——那可能是上一次已死进程留下的陈旧坐标。
static SERVICE_OWNED: AtomicBool = AtomicBool::new(false);

fn state() -> &'static Mutex<Cache> {
    static CACHE: OnceLock<Mutex<Cache>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(Cache::default()))
}

fn lock() -> std::sync::MutexGuard<'static, Cache> {
    // 锁中毒不该让输入法停摆：这份缓存丢了最多退化成跟随全局
    state().lock().unwrap_or_else(|e| e.into_inner())
}

/// 由 KWin 脚本 / GNOME 扩展调用，报告当前焦点应用与客户区位置。
///
/// 空字符串表示「目前没有任何窗口有焦点」（例如所有窗口都最小化），
/// 此时清掉缓存，避免拿上一个应用的名字去套新上下文。
struct FocusService;

/// 客户区偏移的跨进程共享文件。
///
/// `xime-both` 会起两个前端，但 `org.xime.Focus` 只有一个进程抢得到；另一个
/// （通常是 D-Bus 前端）得靠这个文件读到偏移，否则它的候选窗又会偏回窗口顶部。
/// 放在 `XDG_RUNTIME_DIR`：每用户一份、随会话清理，不需要权限处理。
fn offset_file() -> Option<std::path::PathBuf> {
    std::env::var_os("XDG_RUNTIME_DIR")
        .map(|d| std::path::PathBuf::from(d).join("xime-focus-window"))
}

/// 把偏移写进共享文件（`None` = 清除）。旧值相同时不重写，避免每两秒一次保活推送
/// 都在盘上留一笔。
fn publish_offset(pos: Option<(i32, i32)>) {
    // 先短锁做内存去重，磁盘 I/O 全部放在锁外。
    {
        let mut g = lock();
        if g.last_published == Some(pos) {
            return;
        }
        g.last_published = Some(pos);
    }
    let Some(path) = offset_file() else { return };
    match pos {
        Some((x, y)) => {
            let _ = std::fs::write(&path, format!("{x} {y}"));
        }
        None => {
            let _ = std::fs::remove_file(&path);
        }
    }
}

fn read_published_offset() -> Option<(i32, i32)> {
    let text = std::fs::read_to_string(offset_file()?).ok()?;
    let mut it = text.split_whitespace();
    let x: i32 = it.next()?.parse().ok()?;
    let y: i32 = it.next()?.parse().ok()?;
    Some((x, y))
}

#[zbus::interface(name = "org.xime.Focus")]
impl FocusService {
    fn set_active_app(&self, app: String) {
        let app = normalize(&app);
        let mut g = lock();
        if app.is_empty() {
            g.pushed = None;
            g.last = None;
            g.win_pos = None;
            drop(g);
            publish_offset(None);
            return;
        }
        g.pushed = Some(app.clone());
        g.last = Some((app, Source::Push));
    }

    /// 焦点窗口的客户区矩形（屏幕坐标），格式 `"x,y,w,h"`。
    ///
    /// 用字符串而不是四个数字：KWin 的 `callDBus` 把 JS number 推成 `d` 还是 `i`
    /// 并不稳定，签名对不上时调用会**静默失败**，连日志都没有。字符串只有一个
    /// 可能签名，省掉这类排查。
    ///
    /// 宽高非正表示「无效/未知」，此时清掉缓存、候选窗按无偏移处理。
    fn set_active_window_rect(&self, rect: String) {
        let parts: Vec<f64> = rect
            .split(',')
            .filter_map(|s| s.trim().parse::<f64>().ok())
            .collect();
        let pos = match parts.as_slice() {
            [x, y, w, h] if *w > 0.0 && *h > 0.0 && x.is_finite() && y.is_finite() => {
                Some((*x as i32, *y as i32))
            }
            _ => None,
        };
        lock().win_pos = pos;
        publish_offset(pos);
    }

    fn clear_active_app(&self) {
        let mut g = lock();
        g.pushed = None;
        g.last = None;
        g.win_pos = None;
        drop(g);
        publish_offset(None);
    }

    /// 读回最近一次推送。给 `xime --app-name` 排障用——那个命令是独立进程，
    /// 看不到本进程的缓存，只能隔着 D-Bus 问。
    fn get_active_app(&self) -> String {
        lock().pushed.clone().unwrap_or_default()
    }
}

/// 问正在运行的 xime 要「推送进来的应用名」。
///
/// 返回 `Ok(None)` = xime 在跑但还没有推送（扩展/脚本没装或没生效）；
/// `Err` = 没人占这个名字，即 xime 没在跑或没启用推送服务。
pub fn remote_pushed() -> Result<Option<String>, String> {
    futures_lite::future::block_on(async {
        let conn = zbus::Connection::session()
            .await
            .map_err(|e| e.to_string())?;
        let reply = conn
            .call_method(Some(BUS_NAME), OBJ_PATH, Some(IFACE), "GetActiveApp", &())
            .await
            .map_err(|e| e.to_string())?;
        let s: String = reply.body().deserialize().map_err(|e| e.to_string())?;
        Ok::<Option<String>, String>(if s.is_empty() { None } else { Some(s) })
    })
}

/// 起一个后台线程提供 `org.xime.Focus`，接收合成器/扩展的推送。
///
/// 拿不到总线名（同一会话里已有另一个 xime 在服务，例如 `xime-both` 同时跑
/// 两个前端）就安静返回——另一个进程收推送就够了，这里退回自查询。
///
/// 用 `futures-lite` 的 `block_on` 而不是 zbus 的 blocking API：前者已有的依赖
/// 就够，不用为这一个服务多开一个 feature。
pub fn start_service(verbose: bool) {
    std::thread::Builder::new()
        .name("xime-focus-dbus".into())
        .spawn(move || match futures_lite::future::block_on(serve()) {
            Ok(()) => {}
            Err(e) => {
                if verbose {
                    eprintln!("xime: 焦点推送服务未启动（{e}），退回自查询");
                }
            }
        })
        .ok();
}

/// 申请总线名并挂上服务，然后永远挂着等推送。
///
/// 名字被别人占着（同一会话里另一个 xime 进程，例如 `xime-both` 同时跑两个前端）
/// 会在这里返回 `Err`——那个进程收推送就够了，本进程退回自查询。
async fn serve() -> Result<(), zbus::Error> {
    use zbus::connection::Builder;
    // zbus 6 的 Builder 是链式无 Result 的，只有 build() 才可能失败
    let _conn = Builder::session()
        .name(BUS_NAME)
        .serve_at(OBJ_PATH, FocusService)
        .build()
        .await?;

    // 抢到服务名后先清掉上一次死进程留下的陈旧偏移，再标记本进程持有。
    publish_offset(None);
    SERVICE_OWNED.store(true, Ordering::Release);
    let _guard = ServiceOwnedGuard;
    futures_lite::future::pending::<()>().await;
    Ok(())
}

/// `serve()` 退出时复位所有权并清掉共享文件。
struct ServiceOwnedGuard;

impl Drop for ServiceOwnedGuard {
    fn drop(&mut self) {
        SERVICE_OWNED.store(false, Ordering::Release);
        publish_offset(None);
    }
}

/// 当前焦点应用名，已归一化。`None` = 这条链路上拿不到，调用方回退全局。
pub fn current() -> Option<String> {
    resolve().map(|(name, _)| name)
}

/// 同 [`current`]，但连来源一起返回，供 `--app-name` 排障。
pub fn resolve() -> Option<(String, Source)> {
    let pushed = lock().pushed.clone();
    let hit = match pushed {
        Some(p) => Some((p, Source::Push)),
        None => hyprland_active()
            .map(|p| (p, Source::Hyprland))
            .or_else(|| x11_active().map(|p| (p, Source::X11))),
    };
    if let Some((name, src)) = &hit {
        lock().last = Some((name.clone(), *src));
    }
    hit
}

/// 最近一次解析到的名字与来源，只读缓存、不触发新查询。
pub fn last() -> Option<(String, Source)> {
    lock().last.clone()
}

/// 焦点窗口客户区左上角的屏幕坐标；拿不到就是 `(0, 0)`。
///
/// 只用于把 fcitx5 的「相对客户区」光标矩形换算成屏幕坐标。本进程没收到推送时
/// （`xime-both` 下只有拿到 `org.xime.Focus` 的那个前端能收到）读共享文件，所以
/// D-Bus 前端也能拿到 KWin 推来的几何。完全没有就返回零点，行为与修复前一致——
/// 宁可位置不准，也不要位置乱跳。
pub fn window_offset() -> (i32, i32) {
    let mem_pos = lock().win_pos;
    let owned = SERVICE_OWNED.load(Ordering::Acquire);
    window_offset_with(mem_pos, owned, read_published_offset)
}

/// 纯分支逻辑，供单测覆盖「自持时不读陈旧文件」而不碰进程级全局状态。
fn window_offset_with<F>(
    mem_pos: Option<(i32, i32)>,
    service_owned: bool,
    read_file: F,
) -> (i32, i32)
where
    F: FnOnce() -> Option<(i32, i32)>,
{
    if let Some(p) = mem_pos {
        return p;
    }
    if service_owned {
        return (0, 0);
    }
    read_file().unwrap_or((0, 0))
}

/// 本进程能直接查到的来源（不含跨进程的推送缓存），供 `--app-name` 逐条展示。
pub fn probe_local() -> [(&'static str, Option<String>); 2] {
    let way = is_wayland_session();
    [
        ("Hyprland", hyprland_active()),
        (
            "X11",
            if way {
                None // Wayland 会话里这个属性不可信，主动不用
            } else {
                x11_active()
            },
        ),
    ]
}

/// 当前是否 Wayland 会话。X11 兜底只在纯 X11 会话下可信（理由见模块文档）。
pub fn is_wayland_session() -> bool {
    if let Some(t) = std::env::var_os("XDG_SESSION_TYPE") {
        if t.to_string_lossy().eq_ignore_ascii_case("wayland") {
            return true;
        }
    }
    std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty())
}

/// 问 Hyprland：当前活动窗口是哪个 class。
///
/// 不走 `hyprctl` 子进程，而是直连它的 IPC socket——同一个请求、同一份回答，
/// 但省掉 fork+exec（几毫秒 → 几十微秒），在按键路径上差别很大。
/// socket 路径两处都试：0.40 之后在 `$XDG_RUNTIME_DIR/hypr`，更早的在 `/tmp/hypr`。
fn hyprland_active() -> Option<String> {
    let sig = std::env::var("HYPRLAND_INSTANCE_SIGNATURE").ok()?;
    if sig.is_empty() {
        return None;
    }
    let mut paths = Vec::with_capacity(2);
    if let Some(rt) = std::env::var_os("XDG_RUNTIME_DIR") {
        let mut p = std::path::PathBuf::from(rt);
        p.push("hypr");
        p.push(&sig);
        p.push(".socket.sock");
        paths.push(p);
    }
    let mut legacy = std::path::PathBuf::from("/tmp/hypr");
    legacy.push(&sig);
    legacy.push(".socket.sock");
    paths.push(legacy);

    for path in paths {
        let Ok(mut s) = std::os::unix::net::UnixStream::connect(&path) else {
            continue;
        };
        // 合成器不该慢，但绝不为了一个默认值把输入法卡住
        let _ = s.set_read_timeout(Some(std::time::Duration::from_millis(300)));
        if s.write_all(b"activewindow").is_err() {
            continue;
        }
        let mut buf = Vec::new();
        let mut tmp = [0u8; 4096];
        loop {
            match s.read(&mut tmp) {
                Ok(0) => break,
                Ok(n) => buf.extend_from_slice(&tmp[..n]),
                Err(_) => break, // 超时也接受已读到的部分
            }
        }
        if let Some(name) = parse_hyprland(&String::from_utf8_lossy(&buf)) {
            return Some(name);
        }
    }
    None
}

/// 从 Hyprland `activewindow` 的纯文本回答里取 class。
///
/// 回答形如（每行 `键: 值`）：
/// ```text
/// Window 55a1... -> kitty:
///     window: 55a1...
///     class: kitty
///     title: ~
/// ```
/// 优先 `class`，兜底 `initialClass`；两者都没有（没有活动窗口时回答是
/// `Invalid`）就返回 `None`。刻意不解析它的 JSON 变体：那需要引入 JSON 依赖，
/// 而纯文本这一份就够用。
pub fn parse_hyprland(text: &str) -> Option<String> {
    let mut initial = None;
    for line in text.lines() {
        let Some((k, v)) = line.split_once(':') else {
            continue;
        };
        let v = v.trim();
        if v.is_empty() {
            continue;
        }
        if k.trim().eq_ignore_ascii_case("class") {
            return Some(normalize(v));
        }
        if k.trim().eq_ignore_ascii_case("initialclass") && initial.is_none() {
            initial = Some(normalize(v));
        }
    }
    initial
}

/// 读 X11 的 `_NET_ACTIVE_WINDOW` → 该窗口的 `WM_CLASS`。
///
/// 只在纯 X11 会话下调用（Wayland 会话里这个属性会指向陈旧的 XWayland 窗口）。
/// `WM_CLASS` 是两个 NUL 分隔的字符串：instance 在前、class 在后，X 的传统是
/// class 更稳定（`konsole` / `Konsole` 里取后者），所以优先取第二个。
fn x11_active() -> Option<String> {
    if is_wayland_session() {
        return None;
    }
    use x11rb::connection::Connection;
    use x11rb::protocol::xproto::{AtomEnum, ConnectionExt};

    let (conn, screen_num) = x11rb::rust_connection::RustConnection::connect(None).ok()?;
    let root = conn.setup().roots.get(screen_num)?.root;

    let active_atom = conn
        .intern_atom(false, b"_NET_ACTIVE_WINDOW")
        .ok()?
        .reply()
        .ok()?
        .atom;
    let prop = conn
        .get_property(false, root, active_atom, AtomEnum::WINDOW, 0, 1)
        .ok()?
        .reply()
        .ok()?;
    let win = prop.value32()?.next()?;
    if win == 0 {
        return None; // 没有任何窗口被激活（或 WM 不支持 EWMH）
    }

    let class = conn
        .get_property(false, win, AtomEnum::WM_CLASS, AtomEnum::STRING, 0, 1024)
        .ok()?
        .reply()
        .ok()?;
    let raw = String::from_utf8_lossy(&class.value);
    let mut parts = raw.split('\0').filter(|s| !s.trim().is_empty());
    let instance = parts.next();
    let klass = parts.next();
    // class 优先，其次 instance——与 X11 上各输入法框架的取法一致
    klass.or(instance).map(normalize)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_handles_all_four_source_shapes() {
        // KWin resourceClass / Hyprland class
        assert_eq!(normalize("konsole"), "konsole");
        // GNOME 可能给的 gtk application id
        assert_eq!(normalize("org.gnome.Nautilus"), "nautilus");
        // .desktop 后缀
        assert_eq!(normalize("firefox.desktop"), "firefox");
        // 带路径
        assert_eq!(normalize("/usr/bin/Konsole"), "konsole");
        // 带连字符的不要被点号逻辑误伤
        assert_eq!(normalize("code-insiders"), "code-insiders");
        assert_eq!(normalize("  Kitty  "), "kitty");
        assert_eq!(normalize(""), "");
    }

    #[test]
    fn parse_hyprland_reads_class_line() {
        let text = "Window 55a1b2 -> kitty:\n\twindow: 55a1b2\n\tclass: kitty\n\ttitle: ~\n";
        assert_eq!(parse_hyprland(text), Some("kitty".to_string()));
    }

    #[test]
    fn parse_hyprland_falls_back_to_initial_class() {
        // 有的客户端会把 class 在运行时改掉，initialClass 是原始值
        let text = "\twindow: 1\n\tinitialClass: org.gnome.Nautilus\n";
        assert_eq!(parse_hyprland(text), Some("nautilus".to_string()));
    }

    #[test]
    fn parse_hyprland_returns_none_when_no_window() {
        assert_eq!(parse_hyprland("Invalid"), None);
        assert_eq!(parse_hyprland(""), None);
        // 只有标题没有 class 时不该瞎猜
        assert_eq!(parse_hyprland("\ttitle: something\n"), None);
    }

    #[test]
    fn push_wins_over_local_queries() {
        // 没有推送时应走自查询或 None；有推送时必须是推送的值
        FocusService.set_active_app("Kitty".to_string());
        assert_eq!(current(), Some("kitty".to_string()));
        assert_eq!(last().map(|(_, s)| s), Some(Source::Push));

        FocusService.clear_active_app();
        assert_eq!(last(), None, "清空后不应残留上一个应用名");
    }

    #[test]
    fn window_offset_ignores_stale_file_when_service_owned() {
        // 本进程持有 org.xime.Focus 时，内存才是权威真相；磁盘上的旧坐标必须忽略。
        assert_eq!(window_offset_with(None, true, || Some((99, 99))), (0, 0));
    }

    #[test]
    fn window_offset_reads_file_fallback_when_service_not_owned() {
        assert_eq!(
            window_offset_with(None, false, || Some((42, 7))),
            (42, 7),
            "非自持进程才允许读跨进程共享文件"
        );
        assert_eq!(
            window_offset_with(Some((1, 2)), true, || panic!("内存有值时不应读文件")),
            (1, 2)
        );
    }
}
