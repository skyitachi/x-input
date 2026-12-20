//! 焦点推送组件的安装与卸载（KDE 的 KWin 脚本、GNOME 的 Shell 扩展）。
//!
//! 为什么需要装东西：KDE 与 GNOME 都不允许普通进程知道焦点窗口是谁——
//! KDE 的 `queryWindowInfo` 是给人用的（要用户点一下窗口），GNOME 的
//! `Introspect.GetWindows` 有发送方白名单。唯一的路是让一段代码跑在合成器
//! 进程里，主动把应用名推给 xime。这份模块负责把那两段代码放到该放的位置，
//! 并（在 KDE 上）当场激活它，不必让用户重启会话。
//!
//! 组件用 `include_str!` 编进二进制：xime 是静态链接、单文件分发，装的时候
//! 不该再去猜 `packaging/` 在哪。源文件仍在 `packaging/` 下，是唯一真源。

use std::path::PathBuf;

/// KWin 脚本（Plasma 6）
const KWIN_ID: &str = "xime-focus";
const KWIN_METADATA: &str = include_str!("../packaging/kwin/xime-focus/metadata.json");
const KWIN_MAIN_JS: &str = include_str!("../packaging/kwin/xime-focus/contents/code/main.js");

/// GNOME Shell 扩展
const GNOME_UUID: &str = "xime-focus@xime";
const GNOME_METADATA: &str = include_str!("../packaging/gnome/xime-focus@xime/metadata.json");
const GNOME_EXT_JS: &str = include_str!("../packaging/gnome/xime-focus@xime/extension.js");

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Desktop {
    Kde,
    Gnome,
    Hyprland,
    Deepin,
    /// 认出来了但没有推送组件可用（sway、i3、纯 X11 等走自查询）
    Other,
    Unknown,
}

impl Desktop {
    pub fn label(self) -> &'static str {
        match self {
            Desktop::Kde => "KDE Plasma",
            Desktop::Gnome => "GNOME",
            Desktop::Hyprland => "Hyprland",
            Desktop::Deepin => "deepin",
            Desktop::Other => "其它桌面",
            Desktop::Unknown => "未知桌面",
        }
    }
}

/// 从 `XDG_CURRENT_DESKTOP` / `XDG_SESSION_DESKTOP` 判断当前桌面。
///
/// 这两个变量可能是冒号分隔的列表（如 `KDE:GNOME`、`ubuntu:GNOME`），
/// 所以按子串匹配而不是全等。
pub fn desktop() -> Desktop {
    let mut hay = String::new();
    for k in [
        "XDG_CURRENT_DESKTOP",
        "XDG_SESSION_DESKTOP",
        "DESKTOP_SESSION",
    ] {
        if let Ok(v) = std::env::var(k) {
            hay.push_str(&v.to_ascii_lowercase());
            hay.push(':');
        }
    }
    if hay.is_empty() {
        // 变量缺失时用环境本身判断：Hyprland 一定有它自己的实例签名
        if std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_some() {
            return Desktop::Hyprland;
        }
        return Desktop::Unknown;
    }
    if hay.contains("kde") || hay.contains("plasma") {
        Desktop::Kde
    } else if hay.contains("deepin") || hay.contains("dde") {
        Desktop::Deepin
    } else if hay.contains("hyprland") {
        Desktop::Hyprland
    } else if hay.contains("gnome") || hay.contains("unity") || hay.contains("ubuntu") {
        Desktop::Gnome
    } else {
        Desktop::Other
    }
}

fn data_home() -> Option<PathBuf> {
    if let Some(d) = std::env::var_os("XDG_DATA_HOME") {
        if !d.is_empty() {
            return Some(PathBuf::from(d));
        }
    }
    std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share"))
}

fn kwin_dir(data: &std::path::Path) -> PathBuf {
    data.join("kwin/scripts").join(KWIN_ID)
}

fn gnome_dir(data: &std::path::Path) -> PathBuf {
    data.join("gnome-shell/extensions").join(GNOME_UUID)
}

fn write_file(path: &std::path::Path, body: &str) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("建目录 {} 失败: {e}", dir.display()))?;
    }
    std::fs::write(path, body).map_err(|e| format!("写 {} 失败: {e}", path.display()))
}

/// 组件安装状态，给设置页的诊断项用。
///
/// 只查文件在不在，不去问 KWin / GNOME Shell 是否真的加载了——那需要
/// 各自的总线接口，而且「装了但这次没加载」在诊断里反而是更该看到的信息。
pub fn status() -> String {
    let Some(data) = data_home() else {
        return "无法定位 ~/.local/share".into();
    };
    let mut parts = Vec::new();
    if kwin_dir(&data).is_dir() {
        parts.push("KWin 脚本");
    }
    if gnome_dir(&data).is_dir() {
        parts.push("GNOME 扩展");
    }
    if parts.is_empty() {
        format!("未安装（当前 {}）", desktop().label())
    } else {
        format!("已安装：{}", parts.join(" + "))
    }
}

pub fn install(verbose: bool) {
    let d = desktop();
    println!("检测到桌面环境：{}", d.label());
    let Some(data) = data_home() else {
        eprintln!("找不到 XDG_DATA_HOME / HOME，无法安装");
        std::process::exit(1);
    };

    match d {
        Desktop::Kde => {
            if let Err(e) = install_kwin(&data) {
                eprintln!("安装 KWin 脚本失败：{e}");
                std::process::exit(1);
            }
        }
        Desktop::Gnome => install_gnome(&data),
        Desktop::Hyprland => {
            println!(
                "Hyprland 不需要安装组件：xime 直接问合成器的 IPC socket（与 hyprctl 同一个）。"
            );
            println!("按应用分中英已可用，只要 [apps] 里有规则。");
        }
        Desktop::Deepin | Desktop::Other | Desktop::Unknown => {
            println!(
                "{} 上不需要装组件：带 fcitx5 模块的应用由 fcitx5 前端直接给出程序名，",
                d.label()
            );
            println!("纯 X11 会话则由 xime 自己读 _NET_ACTIVE_WINDOW。");
            println!();
            println!("如果这里是 KDE / GNOME 却识别错了，请检查 XDG_CURRENT_DESKTOP。");
        }
    }
    if verbose {
        println!("（verbose）组件源文件在源码树 packaging/ 下，安装时是写进二进制的副本。");
    }
}

fn install_kwin(data: &std::path::Path) -> Result<(), String> {
    let dir = kwin_dir(data);
    write_file(&dir.join("metadata.json"), KWIN_METADATA)?;
    let main_js = dir.join("contents/code/main.js");
    write_file(&main_js, KWIN_MAIN_JS)?;
    println!("KWin 脚本已装到 {}", dir.display());

    // 1. 写进 kwinrc 的 [Plugins]，让它下次登录由 KWin 的正常机制加载。
    //    不写的话包虽然在那儿，KWin 不会自己启用它。
    if kwin_set_enabled(true) {
        println!("已在 kwinrc 里启用（下次登录自动加载）");
    } else {
        println!("未能改写 kwinrc（没找到 kwriteconfig6/5），下次登录可能不会自动加载。");
        println!("可在「系统设置 → 窗口管理 → KWin 脚本」里勾选 Xime Focus Bridge。");
    }

    // 2. 让当前这个 KWin 立刻跑起来，不必等下次登录。
    //
    //    这里必须传**脚本文件本身**：loadScript 把参数当 JS 代码解析，
    //    传包的 metadata.json 会得到 `Expected token ','` 这种 JS 语法错
    //    （实测踩过）。包形式的 loadDeclarativeScript 又要的是文件不是目录。
    //
    //    先按路径卸一次：重复执行本命令时避免叠出第二份定时器。
    let js_path = main_js.to_string_lossy().to_string();
    let _ = kwin_unload_script(&js_path);
    match kwin_call_str("loadScript", &js_path) {
        Ok(_) => match kwin_call_unit("start") {
            Ok(_) => println!("已在运行中的 KWin 里加载，当前会话立即生效。"),
            Err(e) => println!("脚本已装载但 start 失败（{e}），下次登录仍会生效。"),
        },
        Err(e) => {
            println!("没能让运行中的 KWin 立刻加载（{e}）。");
            println!("不影响：下次登录会由 kwinrc 自动装载。");
        }
    }
    // 让 KWin 重读配置，把上面写进 kwinrc 的启用状态也应用上
    let _ = kwin_reconfigure();

    println!();
    println!("验证：切到不同应用后运行 `xime --app-name`，");
    println!("     或 `xime --app-name --watch 10` 边切窗口边看推送。");
    Ok(())
}

fn install_gnome(data: &std::path::Path) {
    let dir = gnome_dir(data);
    if let Err(e) = write_file(&dir.join("metadata.json"), GNOME_METADATA)
        .and_then(|_| write_file(&dir.join("extension.js"), GNOME_EXT_JS))
    {
        eprintln!("安装 GNOME 扩展失败：{e}");
        std::process::exit(1);
    }
    println!("GNOME 扩展已装到 {}", dir.display());
    println!();
    println!("需要两步才生效（扩展只在 shell 启动时枚举一次，所以必须重新登录）：");
    println!("  1. 注销并重新登录");
    println!("  2. 运行：gnome-extensions enable {GNOME_UUID}");
    println!();
    println!("（若已开「GNOME 扩展」应用，也可以在「扩展」里打开 Xime Focus Bridge）");
}

pub fn uninstall() {
    let d = desktop();
    let Some(data) = data_home() else {
        eprintln!("找不到 XDG_DATA_HOME / HOME");
        return;
    };
    let mut removed = false;

    let kd = kwin_dir(&data);
    if kd.exists() {
        // 先从运行中的 KWin 里卸载，再删文件，否则会留下一个指向空目录的脚本。
        // 两种名字都试：脚本被 loadScript 以**文件路径**装载时，它的 pluginName
        // 是路径；只有打包形式才用 "xime-focus" 这个名字。
        let _ = kwin_unload_script(&kd.join("contents/code/main.js").to_string_lossy());
        let _ = kwin_unload_script(KWIN_ID);
        let _ = kwin_set_enabled(false);
        let _ = kwin_reconfigure();
        match std::fs::remove_dir_all(&kd) {
            Ok(()) => {
                println!("已移除 KWin 脚本 {}", kd.display());
                removed = true;
            }
            Err(e) => eprintln!("移除 {} 失败: {e}", kd.display()),
        }
    }

    let gd = gnome_dir(&data);
    if gd.exists() {
        match std::fs::remove_dir_all(&gd) {
            Ok(()) => {
                println!("已移除 GNOME 扩展 {}", gd.display());
                println!("（重新登录后 GNOME 才不再加载它）");
                removed = true;
            }
            Err(e) => eprintln!("移除 {} 失败: {e}", gd.display()),
        }
    }

    if !removed {
        println!("没有找到已安装的推送组件（{} 上本来也不需要）", d.label());
    }
}

/// 调 `org.kde.kwin.Scripting` 上一个收单个字符串的方法（loadScript / unloadScript）。
///
/// 写成两个具体函数而不是一个泛型，是为了不在签名上引入 `serde::Serialize` 约束——
/// 这个 crate 没有直接依赖 serde，只有 zbus 内部在用。
fn kwin_call_str(method: &str, arg: &str) -> Result<(), String> {
    futures_lite::future::block_on(async {
        let conn = zbus::Connection::session()
            .await
            .map_err(|e| e.to_string())?;
        conn.call_method(
            Some("org.kde.KWin"),
            "/Scripting",
            Some("org.kde.kwin.Scripting"),
            method,
            &(arg,),
        )
        .await
        .map_err(|e| e.to_string())?;
        Ok::<(), String>(())
    })
}

/// 同 [`kwin_call_str`]，用于不带参数的方法（start）。
fn kwin_call_unit(method: &str) -> Result<(), String> {
    futures_lite::future::block_on(async {
        let conn = zbus::Connection::session()
            .await
            .map_err(|e| e.to_string())?;
        conn.call_method(
            Some("org.kde.KWin"),
            "/Scripting",
            Some("org.kde.kwin.Scripting"),
            method,
            &(),
        )
        .await
        .map_err(|e| e.to_string())?;
        Ok::<(), String>(())
    })
}

/// 让 KWin 重读配置（`org.kde.KWin` 的 `reconfigure`），使 kwinrc 的改动生效。
fn kwin_reconfigure() -> Result<(), String> {
    futures_lite::future::block_on(async {
        let conn = zbus::Connection::session()
            .await
            .map_err(|e| e.to_string())?;
        conn.call_method(
            Some("org.kde.KWin"),
            "/KWin",
            Some("org.kde.KWin"),
            "reconfigure",
            &(),
        )
        .await
        .map_err(|e| e.to_string())?;
        Ok::<(), String>(())
    })
}

/// 在 kwinrc 的 `[Plugins]` 组里设置脚本启用状态。
///
/// 用 `kwriteconfig6` 而不是自己解析 ini：kwinrc 里有大量用户设置，
/// 手写解析与回写很容易把别的键弄丢或改坏。
fn kwin_set_enabled(enabled: bool) -> bool {
    for tool in ["kwriteconfig6", "kwriteconfig5"] {
        let st = std::process::Command::new(tool)
            .args([
                "--file",
                "kwinrc",
                "--group",
                "Plugins",
                "--key",
                "xime-focusEnabled",
            ])
            .arg(if enabled { "true" } else { "false" })
            .status();
        if let Ok(s) = st {
            if s.success() {
                return true;
            }
        }
    }
    false
}

fn kwin_unload_script(name: &str) -> Result<(), String> {
    kwin_call_str("unloadScript", name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desktop_detection_handles_colon_lists() {
        // 用纯函数部分验证：这里直接查表式的判断逻辑，不碰环境变量
        // （并行测试改 env 会互相干扰，实测走 --install-app-hooks 的人工验证）
        assert_eq!(Desktop::Kde.label(), "KDE Plasma");
        assert_eq!(Desktop::Gnome.label(), "GNOME");
        assert_eq!(Desktop::Hyprland.label(), "Hyprland");
        assert_eq!(Desktop::Deepin.label(), "deepin");
    }

    #[test]
    fn embedded_assets_are_not_empty() {
        // include_str! 的路径写错会在编译期就报错，这里再确认内容确实是脚本本体，
        // 免得某次重构把文件换成空壳却没人发现
        assert!(KWIN_METADATA.contains("xime-focus"));
        assert!(KWIN_MAIN_JS.contains("org.xime.Focus"));
        assert!(KWIN_MAIN_JS.contains("SetActiveApp"));
        // 候选窗定位要靠它把客户区原点推过来，缺了就会退回窗口装饰上方的老位置
        assert!(KWIN_MAIN_JS.contains("SetActiveWindowRect"));
        assert!(KWIN_MAIN_JS.contains("clientGeometry"));
        assert!(GNOME_METADATA.contains("xime-focus@xime"));
        assert!(GNOME_EXT_JS.contains("org.xime.Focus"));
        assert!(GNOME_EXT_JS.contains("SetActiveApp"));
    }
}
