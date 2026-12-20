//! 命令行解析、诊断检查、离屏渲染探针与解码微基准。

use crate::app_hooks;
use crate::app_mode;
use crate::app_name;
use crate::config;
use crate::dict;
use crate::en;
use crate::engine::Engine;
use crate::font;
use crate::keymap::{self, Keymap};
use crate::layer_popup;
use crate::popup;
use crate::proto;
use crate::render::Canvas;
use crate::session::page_range;
use crate::ui_slint;
use crate::wayland::Frontend;
use crate::wire::{self, Conn, DISPLAY_ID};
use crate::x11_popup;
use crate::zh;

// 版本号只有一个来源：Cargo.toml。scripts/bump-version.sh 每次构建前把它
// 的 patch 位 +1，编译期由 cargo 注入，所以 --version、deb 包名、Arch pkgver
// 三者永远一致，不会再出现常量写死后忘改的情况。
pub(crate) const VERSION: &str = env!("CARGO_PKG_VERSION");

pub(crate) fn usage() {
    println!("xime {VERSION} — Wayland 原生的中文输入法（含英文补全）");
    println!();
    println!("用法: xime [选项]");
    println!("  --verbose           打印协议与按键处理细节");
    println!("  --frontend FE       输入法协议前端: auto(默认) | v2 | v1");
    println!("                      v2: Hyprland/sway/labwc；v1: KDE/KWin（由 KWin 拉起时自动选）");
    println!("  --inline-candidates 把候选塞进 preedit 由应用字体渲染（不建候选窗）");
    println!(
        "  --legacy-ui         候选窗用手写 Canvas 渲染（默认用 Slint 软件渲染）；对照/救急用"
    );
    println!("  --popup FORM        候选窗形态: horizontal(默认) | vertical | grid");
    println!("  --popup-cols N      网格形态的列数（默认 3）");
    println!("  --theme NAME        候选窗主题: plasma(KDE Plasma) | omarchy(Omarchy)");
    println!("                      | skin:皮肤名 | fcitx:主题名 | 主题文件路径");
    println!("                      例: --theme plasma 或 --theme omarchy");
    println!("  --list-themes       分组列出内置主题、MSIME 皮肤包与 fcitx5 主题");
    println!("  --dump-theme        打印当前生效主题的完整色槽、度量与显示开关（排查配置用）");
    println!(
        "  --zh VARIANT        输出形态: hans(默认,简体) | hant(繁体)；运行中 Ctrl+Shift+F 切换"
    );
    println!(
        "  --en                启动即英文模式（默认不出候选窗，按键直接进应用，与 fcitx5 一致）"
    );
    println!("  --en-completion     英文模式启用前缀补全 + 候选窗（旧行为，按需开启）");
    println!("  --check             诊断：检查协议可用性与接线状态");
    println!("  --dbus              仅以 fcitx5 DBus 前端运行（接管 org.fcitx.Fcitx5）");
    println!("                      用于微信/WPS/Electron/GNOME/X11 等自带 fcitx5-qt 的程序；");
    println!("                      与 fcitx5 互斥；单独运行时不含 Wayland 前端");
    println!("  --both              单进程同时运行 Wayland + fcitx5 DBus 两个前端");
    println!("                      （xime-both 默认走这条；无 Wayland 席位时自动退化为纯 DBus）");
    println!("  --ibus              以 IBus 引擎运行（接管 org.freedesktop.IBus.Xime）");
    println!("                      用于 GNOME：Mutter 不实现 zwp_input_method_v2，而 GTK4 /");
    println!("                      Firefox / Chromium 只认 IBus；需要 ibus-daemon 在跑");
    println!("  --query 拼音        打印该拼音串的候选与解码代价（调参用）");
    println!(
        "  --render-test PATH [拼音] [页码]  把候选窗渲染成 BMP（可用 --popup/--theme 预览各形态）"
    );
    println!("  --add-word KEY VALUE [WEIGHT]  写入用户词到学习日志（KEY 为不带声调的拼音）");
    println!("  --del-word KEY VALUE           从学习日志删除用户词");
    println!("  --clear-typos                  只清空错拼学习与原样抑制记录");
    println!("  --unsuppress-typo INPUT        解除某个原样上屏串的错拼抑制");
    println!("  --ui-probe PATH [拼音] [scale] [页码]  用 Slint 软件渲染器画候选条写 BMP（可指定缩放/页码）");
    println!("  --osd-probe PATH [标签] [scale]  同上，画中英切换提示（默认「EN」）");
    println!(
        "  --popup-x11-test [x,y] ['候选|候选']  把 X11 自绘候选窗贴到指定位置亮 8 秒（不接 DBus）"
    );
    println!(
        "  --popup-layer-test [x,y] ['候选|候选']  同上，走 layer-shell overlay 层（能压住启动器）"
    );
    println!("  --probe             枚举合成器提供的全局对象");
    println!("  --bench             解码性能测试");
    println!("  --keymap-test PATH  解析一份 XKB keymap 并抽查按键");
    println!("  --app-modes         查看 [apps] 规则与按应用记住的输入法状态");
    println!("  --clear-app-modes   清空按应用记住的输入法状态（回到 [apps] 规则/全局默认）");
    println!("  --app-name          排查：当前焦点应用名、来源，以及最终会用的中英模式");
    println!("  --install-app-hooks 安装当前桌面所需的焦点推送组件（KDE 脚本 / GNOME 扩展）");
    println!("  --uninstall-app-hooks 卸载上面的组件");
    println!("  --version           显示版本");
    println!();
    println!("按应用设默认输入法：在 ~/.config/xime/config.ini 写");
    println!("  [apps]");
    println!("  konsole = en        # 终端默认英文（支持尾通配 code* = en）");
    println!("  workbuddy = zh      # 聊天/文档默认中文");
    println!("  （多条命中取最具体的：精确名 > 长前缀 > 短前缀）");
    println!(
        "  （Wayland 经桌面焦点组件、DBus 前端经 fcitx5 program 字段获取；IBus 链路通常拿不到）"
    );
}

/// 取 `--flag value` 的值
pub(crate) fn flag_value(args: &[String], name: &str) -> Option<String> {
    let i = args.iter().position(|a| a == name)?;
    args.get(i + 1).cloned()
}

/// 从命令行解析候选窗样式覆盖项。
///
/// 只负责「用户显式写了什么」；与磁盘配置的合并交给
/// [`config::style_from`]，这样热重载时 CLI 覆盖不会被丢掉。
pub(crate) fn parse_cli_overrides(args: &[String]) -> config::CliOverrides {
    let mut overrides = config::CliOverrides::default();
    if let Some(v) = flag_value(args, "--popup") {
        match popup::Layout::parse(&v) {
            Some(l) => overrides.layout = Some(l),
            None => {
                eprintln!("xime: 未知候选窗形态 {v}（可选 horizontal/vertical/grid）");
                std::process::exit(2);
            }
        }
    }
    if let Some(v) = flag_value(args, "--popup-cols") {
        match v.parse::<usize>() {
            Ok(n) if (1..=9).contains(&n) => overrides.cols = Some(n),
            _ => {
                eprintln!("xime: --popup-cols 需要 1..9 的整数");
                std::process::exit(2);
            }
        }
    }
    if let Some(v) = flag_value(args, "--theme") {
        match config::resolve_theme(&v) {
            Some(t) => overrides.theme = Some(t),
            // 兼容旧写法：--theme light / dark 已在 resolve_theme 里处理，
            // 走到这里说明名字既不是内置也不是文件，也不是已知 fcitx 主题
            None => {
                eprintln!(
                    "xime: 未知主题 {v}\n  可用：plasma | omarchy | skin:皮肤名 | fcitx:主题名 | /path/to/skin.toml"
                );
                std::process::exit(2);
            }
        }
    }
    overrides
}

/// 从命令行解析输出形态（简体 / 繁体）
pub(crate) fn parse_variant(args: &[String]) -> zh::Variant {
    match flag_value(args, "--zh") {
        Some(v) => match zh::Variant::parse(&v) {
            Some(x) => x,
            None => {
                eprintln!("xime: 未知输出形态 {v}（可选 hans/hant）");
                std::process::exit(2);
            }
        },
        None => zh::Variant::Hans,
    }
}

/// 从命令行解析协议前端选择
pub(crate) fn parse_frontend(args: &[String]) -> Frontend {
    match flag_value(args, "--frontend") {
        Some(v) => match Frontend::parse(&v) {
            Some(f) => f,
            None => {
                eprintln!("xime: 未知前端 {v}（可选 auto/v2/v1）");
                std::process::exit(2);
            }
        },
        None => Frontend::Auto,
    }
}

/// `--app-name`：把「当前是谁在收键盘」这条链路的每一段都摊开。
pub(crate) fn app_name_probe() {
    let d = app_hooks::desktop();
    println!("桌面环境 {}", d.label());
    for k in [
        "XDG_CURRENT_DESKTOP",
        "XDG_SESSION_TYPE",
        "WAYLAND_DISPLAY",
        "DISPLAY",
        "HYPRLAND_INSTANCE_SIGNATURE",
    ] {
        match std::env::var(k) {
            Ok(v) if !v.is_empty() => println!("  {k}={v}"),
            _ => println!("  {k}=（未设置）"),
        }
    }
    println!();

    // 1. 在跑的那个 xime 收到的推送（本进程看不到它的缓存，只能隔总线问）
    let pushed = match app_name::remote_pushed() {
        Ok(Some(p)) => {
            println!("推送   {p}");
            Some(p)
        }
        Ok(None) => {
            println!("推送   xime 在跑，但还没收到推送（组件没装 / 没生效）");
            None
        }
        Err(_) => {
            println!("推送   xime 没在跑，或该进程没启用推送服务");
            None
        }
    };

    // 2. 本进程能直接查到的来源
    let mut local = None;
    for (name, hit) in app_name::probe_local() {
        match hit {
            Some(p) => {
                println!("{name:<6} {p}");
                if local.is_none() {
                    local = Some(p);
                }
            }
            None => println!("{name:<6} （拿不到）"),
        }
    }
    println!();

    // 3. 最终会用的模式：记忆 > [apps] 规则 > 全局
    let Some(program) = pushed.or(local) else {
        println!("结论   拿不到应用名 → 跟随全局中英状态");
        println!();
        println!("KDE / GNOME 上推送缓存存在 xime 进程里，xime 没跑时这里读不到；");
        println!("用 `xime --app-name --watch 10` 单独监听，边切窗口边看。");
        println!("组件没装的话先跑 `xime --install-app-hooks`。");
        return;
    };
    let cfg = config::Settings::load();
    let memo = app_mode::get(&program);
    let rule = config::match_app(&cfg.apps, &program);
    println!("应用   {program}");
    match (memo, rule) {
        (Some(m), _) => println!(
            "结论   {}（按应用记忆，优先于 [apps] 规则{}）",
            if m { "中文" } else { "英文" },
            match rule {
                Some(r) => format!("，规则给的是{}", if r { "中文" } else { "英文" }),
                None => String::new(),
            }
        ),
        (None, Some(r)) => println!("结论   {}（[apps] 规则）", if r { "中文" } else { "英文" }),
        (None, None) => println!("结论   跟随全局（既没记忆也没规则命中）"),
    }
}

/// `--app-name --watch N`：自己当一次推送接收方，实时看合成器/扩展有没有在推。
pub(crate) fn app_name_watch(secs: u64) {
    let secs = secs.clamp(1, 120);
    app_name::start_service(true);
    println!("监听 {secs} 秒 —— 现在请在几个窗口之间切换焦点…");
    let start = std::time::Instant::now();
    let mut last_seen = String::new();
    let mut got_any = false;
    while start.elapsed() < std::time::Duration::from_secs(secs) {
        std::thread::sleep(std::time::Duration::from_millis(250));
        if let Some((name, src)) = app_name::last() {
            if name != last_seen {
                println!("  [{}] {name}", src.label());
                last_seen = name;
                got_any = true;
            }
        }
    }
    if !got_any {
        println!("  没收到任何推送。");
        println!("  - KDE：确认 `xime --install-app-hooks` 已跑过，或在系统设置里启用该脚本");
        println!(
            "  - GNOME：扩展要重新登录后才被枚举，然后 `gnome-extensions enable xime-focus@xime`"
        );
    }
}

/// 列出内置主题、MSIME 皮肤包与 fcitx5 主题
pub(crate) fn list_themes() {
    println!("内置主题（2 套）:");
    for (name, label) in [
        (
            "plasma",
            "KDE Plasma（Breeze 风格，自动跟随系统明暗与强调色）",
        ),
        (
            "omarchy",
            "Omarchy（Tokyo Night / Hyprland 风格，支持自动同步 Omarchy 主题）",
        ),
    ] {
        println!("  {name:<12} {label}");
    }

    println!();
    println!("MSIME 皮肤包（--theme skin:名字，或直接给 skin.toml 路径）:");
    let skins = xime_core::skin::list_skins();
    if skins.is_empty() {
        println!("  未安装（放到 ~/.config/xime/skins/<名字>/skin.toml 即可被扫描到）");
    } else {
        for (id, path) in skins {
            println!("  skin:{:<12} {}", id, path.display());
        }
    }

    println!();
    let themes = config::list_fcitx();
    if themes.is_empty() {
        println!("fcitx5 主题（--theme fcitx:名字 即可启用）:");
        println!("  没有找到（已查找 ~/.local/share/fcitx5/themes 与 /usr/share/fcitx5/themes）");
        return;
    }
    println!("fcitx5 主题（--theme fcitx:名字 即可启用）:");
    for (name, path) in themes {
        println!("  fcitx:{:<12} {}", name, path.display());
    }
}

/// 打印当前生效的主题，排查配置问题时用
pub(crate) fn dump_theme(s: &popup::Style) {
    let t = &s.theme;
    let m = &t.metrics;
    println!(
        "主题   {} ({})",
        t.name,
        if t.dark { "dark" } else { "light" }
    );
    println!("形态   {}  cols={}", s.layout.name(), s.cols);
    println!(
        "颜色   bg={} border={} text={} number={} accent={}",
        config::to_hex(t.colors.bg),
        config::to_hex(t.colors.border),
        config::to_hex(t.colors.text),
        config::to_hex(t.colors.number),
        config::to_hex(t.colors.accent)
    );
    println!(
        "       sel_bg={} sel_text={} sel_number={}",
        config::to_hex(t.colors.sel_bg),
        config::to_hex(t.colors.sel_text),
        config::to_hex(t.colors.sel_number)
    );
    println!(
        "       preedit={} caret={} selected_bar={}",
        config::to_hex(t.colors.preedit),
        config::to_hex(t.colors.preedit_caret),
        config::to_hex(t.colors.selected_bar)
    );
    println!(
        "度量   pad=({},{}) item_pad_x={} item_gap={} row_gap={}",
        m.pad_x, m.pad_y, m.item_pad_x, m.item_gap, m.row_gap
    );
    println!(
        "       radius={} hl_radius={} hl_pad_y={} border_width={} font_size={} opacity={} min_width={}",
        m.radius, m.hl_radius, m.hl_pad_y, m.border_w, m.font_size, m.opacity, m.min_width
    );
    println!(
        "开关   show_header={} show_preedit={} show_page_number={} show_selected_bar={} show_shadow={} number_with_dot={}",
        m.show_header,
        m.show_preedit,
        m.show_page_number,
        m.show_selected_bar,
        m.show_shadow,
        m.number_with_dot
    );
}

/// 诊断：只看协议是否齐全，不进入事件循环
pub(crate) fn check(variant: zh::Variant) {
    let mut c = match Conn::connect() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("无法连接合成器: {e}");
            std::process::exit(1);
        }
    };
    // 是「合成器把连接塞过来」还是「自己连」——直接决定 KDE 下能不能拿到席位
    match wire::inherited_socket_str() {
        Some(fd) => println!(
            "连接方式：WAYLAND_SOCKET={}（由合成器/会话拉起，可绑定输入法席位）",
            fd.trim()
        ),
        None => println!(
            "连接方式：自行连接 WAYLAND_DISPLAY（普通客户端；KDE 下须由 KWin 拉起才拿得到席位）"
        ),
    }
    let reg = c.alloc_id();
    let cb = c.alloc_id();
    proto::get_registry(&mut c, reg).expect("发 get_registry 失败");
    proto::sync(&mut c, cb).expect("发 sync 失败");

    let mut have: Vec<(u32, String, u32)> = Vec::new();
    let mut done = false;
    for _ in 0..50 {
        if c.wait(500).is_err() || c.fill().is_err() {
            break;
        }
        while let Some(mut m) = c.next_msg() {
            if m.obj == reg && m.opcode == 0 {
                let name = m.args.u32();
                let iface = m.args.string().unwrap_or_default();
                let v = m.args.u32();
                have.push((name, iface, v));
            } else if m.obj == cb && m.opcode == 0 {
                done = true;
            }
        }
        if done {
            break;
        }
    }

    let has_v2 = have.iter().any(|(_, h, _)| h == proto::IFACE_INPUT_METHOD);
    let has_v1 = have
        .iter()
        .any(|(_, h, _)| h == proto::IFACE_INPUT_METHOD_V1);
    let has_panel = have.iter().any(|(_, h, _)| h == proto::IFACE_INPUT_PANEL);

    let mut ok = true;
    println!("协议可用性：");
    for w in [proto::IFACE_COMPOSITOR, proto::IFACE_SHM, proto::IFACE_SEAT] {
        let has = have.iter().any(|(_, h, _)| h == w);
        println!("  {:<38} {}", w, if has { "可用" } else { "缺失" });
        if !has {
            ok = false;
        }
    }

    // 输入法席位：v2（wlroots 系）与 v1（KWin）二选一，有哪个用哪个
    match (has_v2, has_v1) {
        (true, _) => println!("  {:<38} 可用（zwp_input_method_manager_v2）", "输入法席位"),
        (false, true) => println!(
            "  {:<38} 可用（zwp_input_method_v1，KWin 拉起时）",
            "输入法席位"
        ),
        (false, false) => {
            println!("  {:<38} 缺失", "输入法席位");
            ok = false;
        }
    }
    if has_v1 {
        println!(
            "  {:<38} {}",
            "候选窗角色（v1）",
            if has_panel {
                "可用（zwp_input_panel_v1）"
            } else {
                "缺失，候选窗只能用 --inline-candidates"
            }
        );
    }

    // 全局接口存在 ≠ 拿得到：v2 的席位同一时刻只属于一个客户端
    let seat_g = have
        .iter()
        .find(|(_, h, _)| h == proto::IFACE_SEAT)
        .cloned();
    let mgr_g = have
        .iter()
        .find(|(_, h, _)| h == proto::IFACE_INPUT_METHOD)
        .cloned();
    if let (Some((seat_name, _, seat_ver)), Some((mgr_name, _, _))) = (seat_g, mgr_g) {
        match probe_seat(&mut c, reg, seat_name, seat_ver, mgr_name) {
            Ok(true) => println!("  {:<38} 空闲，xime 可以接管", "input-method 席位"),
            Ok(false) => {
                println!("  {:<38} 已被占用（另一个输入法持有）", "input-method 席位");
            }
            Err(e) => println!("  {:<38} 探测失败：{e}", "input-method 席位"),
        }
    }

    let ti: Vec<&str> = [
        "zwp_text_input_manager_v3",
        "zwp_text_input_manager_v2",
        "zwp_text_input_manager_v1",
    ]
    .into_iter()
    .filter(|w| have.iter().any(|(_, h, _)| h == w))
    .collect();
    match ti.split_first() {
        Some((best, rest)) => {
            let extra = if rest.is_empty() {
                String::new()
            } else {
                format!(
                    "；另有 {}",
                    rest.iter()
                        .map(|h| h.rsplit('_').next().unwrap_or(h))
                        .collect::<Vec<_>>()
                        .join("、")
                )
            };
            println!("  {:<38} 可用（{best}{extra}）", "text-input（应用侧）")
        }
        None => println!(
            "  {:<38} 缺失，终端/应用无法把焦点交给输入法",
            "text-input（应用侧）"
        ),
    }

    // 席位一山不容二虎：fcitx5/ibus 在跑时 xime 一定拿不到席位
    let others = running_imes();
    if others.is_empty() {
        println!("  {:<38} 无", "其他输入法进程");
    } else {
        println!("  {:<38} {}", "其他输入法进程", others.join(", "));
        println!(
            "      → 切换输入法用 xime-switch（别直接 pkill：Omarchy 的 fcitx5 是\n        systemd 用户单元，Restart=always 两秒后就会把它拉回来）"
        );
    }

    println!();
    println!("数据目录：{}", crate::data::data_dir_label());
    println!("内置词条：{} 条", dict::word_count());
    println!(
        "英文词表：{} 词（前缀补全，Shift 切换中英）",
        en::word_count()
    );
    println!("字形数量：{} 个", font::Atlas::get().count());
    let (nc, np, nw) = zh::stats();
    println!(
        "简繁数据：{nc} 个单字映射 / {np} 条词级例外 / {nw} 条词表（{} 条繁体形词条）",
        zh::trad_word_count()
    );
    println!(
        "输出形态：{}（--zh hant 或运行时 Ctrl+Shift+F 切换）",
        variant.label()
    );
    if !has_v2 && !has_v1 {
        eprintln!(
            "合成器没提供任何输入法协议：GNOME/Mutter 两者都没有；\n\
             KDE 下则说明这条连接不是 KWin 交给输入法的那条。"
        );
    } else if !has_v2 {
        eprintln!(
            "当前只有 zwp_input_method_v1（KDE/KWin）：必须由 KWin 拉起才能拿到席位，\n\
             系统设置 → 键盘 → 虚拟键盘里选 xime，或 xime-setup --auto。"
        );
    }
    if !ok {
        std::process::exit(1);
    }
}

/// 扫 /proc 找出正在跑的其它输入法（它们会占掉 input-method 席位）
fn running_imes() -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let Ok(dir) = std::fs::read_dir("/proc") else {
        return out;
    };
    for e in dir.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if !name.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let Ok(cmd) = std::fs::read_to_string(e.path().join("cmdline")) else {
            continue;
        };
        let argv0 = cmd.split('\0').next().unwrap_or("");
        let base = argv0.rsplit('/').next().unwrap_or("");
        if matches!(base, "fcitx5" | "fcitx" | "ibus-daemon" | "ibus") {
            out.push(base.to_string());
        }
    }
    out.sort();
    out.dedup();
    out
}

/// 真正申请一次 input-method，判断席位是否空闲。
fn probe_seat(
    c: &mut Conn,
    reg: u32,
    seat_name: u32,
    seat_ver: u32,
    mgr_name: u32,
) -> std::io::Result<bool> {
    let seat = c.alloc_id();
    proto::bind(c, reg, seat_name, proto::IFACE_SEAT, seat_ver.min(5), seat)?;
    let mgr = c.alloc_id();
    proto::bind(c, reg, mgr_name, proto::IFACE_INPUT_METHOD, 1, mgr)?;
    let im = c.alloc_id();
    proto::im_get_input_method(c, mgr, seat, im)?;

    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(400);
    while std::time::Instant::now() < deadline {
        if c.wait(80)? {
            c.fill()?;
        }
        while let Some(m) = c.next_msg() {
            // zwp_input_method_v2.unavailable = opcode 6
            if m.obj == im && m.opcode == 6 {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

/// 把候选窗渲染成 BMP，用于肉眼校验字形、布局与配色
pub(crate) fn render_test(
    path: &str,
    input: &str,
    page: usize,
    style: &popup::Style,
    variant: zh::Variant,
    english: bool,
) {
    let (cands, mode, label) = if english {
        let mut e = en::EnEngine::new();
        for ch in input.chars() {
            e.push_char(ch, style.max_items());
        }
        (
            e.cands.clone(),
            popup::Mode::En,
            format!("英文/{}", e.case_mode_label()),
        )
    } else {
        dict::init();
        let mut e = Engine::new();
        e.set_variant(variant);
        for c in input.chars() {
            e.push_char(c);
        }
        (
            e.cands.clone(),
            popup::Mode::Zh,
            variant.label().to_string(),
        )
    };

    let (start, end) = page_range(cands.len(), page, style.max_items());
    let shown: Vec<String> = cands[start..end].to_vec();
    if shown.is_empty() {
        eprintln!("无候选");
        std::process::exit(1);
    }
    let probe = Canvas::new(1, 1);
    let (w, h) = popup::measure(&probe, &shown, style);
    let mut c = Canvas::new(w, h);
    popup::paint(&mut c, &shown, style, mode);
    match c.write_bmp(path) {
        Ok(()) => println!(
            "已写出 {path}  {w}x{h}  形态 {}（{} 列）  配色 {}  字体 {}  候选 {} 条",
            style.layout.name(),
            style.cols,
            style.theme.name.as_str(),
            label,
            shown.len()
        ),
        Err(e) => eprintln!("写 BMP 失败: {e}"),
    }
}

/// X11 自绘候选窗的外观自测：不接 DBus，直接把候选条贴到指定位置亮 8 秒。
pub(crate) fn popup_x11_test(args: &[String], style: popup::Style) {
    let i = args
        .iter()
        .position(|a| a == "--popup-x11-test")
        .unwrap_or(0);
    let pos = args
        .get(i + 1)
        .and_then(|s| {
            let (x, y) = s.split_once(',')?;
            Some((x.trim().parse::<i32>().ok()?, y.trim().parse::<i32>().ok()?))
        })
        .unwrap_or((200, 300));
    let cands: Vec<String> = match args.get(i + 2) {
        Some(s) => s.split('|').map(|x| x.to_string()).collect(),
        None => vec![
            "你好".into(),
            "妳好".into(),
            "你号".into(),
            "呢好".into(),
            "尼号".into(),
            "👋".into(),
        ],
    };
    let popup = match x11_popup::Popup::spawn_with_style(style) {
        Some(p) => p,
        None => {
            eprintln!("xime: X11 自绘候选窗不可用（检查 DISPLAY 与合成器）");
            std::process::exit(1);
        }
    };
    let frame = popup::CandidateFrame {
        preedit: "nihao".into(),
        cands: cands.clone(),
        selected: 0,
        page_index: 0,
        page_count: 5,
        has_prev: false,
        has_next: true,
        mode: popup::Mode::Zh,
    };
    popup.show_frame((pos.0, pos.1, 2, 20), &frame);
    println!(
        "候选窗已显示在 {},{}  {} 条候选，8 秒后收起",
        pos.0,
        pos.1,
        cands.len()
    );
    std::thread::sleep(std::time::Duration::from_secs(8));
    popup.hide();
}

/// layer-shell 候选窗外观自测：不接 DBus，直接把候选条贴到指定位置亮 8 秒。
pub(crate) fn popup_layer_test(args: &[String], style: popup::Style) {
    let i = args
        .iter()
        .position(|a| a == "--popup-layer-test")
        .unwrap_or(0);
    let pos = args
        .get(i + 1)
        .and_then(|s| {
            let (x, y) = s.split_once(',')?;
            Some((x.trim().parse::<i32>().ok()?, y.trim().parse::<i32>().ok()?))
        })
        .unwrap_or((200, 300));
    let cands: Vec<String> = match args.get(i + 2) {
        Some(s) => s.split('|').map(|x| x.to_string()).collect(),
        None => vec![
            "你好".into(),
            "妳好".into(),
            "你号".into(),
            "呢好".into(),
            "尼号".into(),
            "👋".into(),
        ],
    };
    let popup = match layer_popup::Popup::spawn_with_style(style) {
        Some(p) => p,
        None => {
            eprintln!("xime: layer-shell 候选窗不可用（检查 WAYLAND_DISPLAY 与合成器）");
            std::process::exit(1);
        }
    };
    let frame = popup::CandidateFrame {
        preedit: "nihao".into(),
        cands: cands.clone(),
        selected: 0,
        page_index: 0,
        page_count: 5,
        has_prev: false,
        has_next: true,
        mode: popup::Mode::Zh,
    };
    popup.show_frame((pos.0, pos.1, 2, 20), &frame);
    println!(
        "layer-shell 候选窗已显示在 {},{}  {} 条候选，8 秒后收起",
        pos.0,
        pos.1,
        cands.len()
    );
    std::thread::sleep(std::time::Duration::from_secs(8));
    popup.hide();
}

/// Slint 候选条渲染探针：用 Slint 软件渲染器画一条候选并写 BMP，供肉眼校验。
pub(crate) fn ui_probe(path: &str, input: &str, scale: f32, page: usize, style: &popup::Style) {
    dict::init();
    let mut e = Engine::new();
    for c in input.chars() {
        e.push_char(c);
    }
    let page_size = style.max_items().max(1);
    let page_count = e.cands.len().div_ceil(page_size).max(1);
    let (start, end) = page_range(e.cands.len(), page, page_size);
    let cands: Vec<String> = e.cands[start..end].to_vec();
    if cands.is_empty() {
        eprintln!("无候选");
        std::process::exit(1);
    }
    let has_prev = page > 0;
    let has_next = end < e.cands.len();
    let mut ui = match ui_slint::SlintUi::new(scale, style) {
        Some(u) => u,
        None => {
            eprintln!("Slint 平台初始化失败（可能测试进程里已有平台）");
            std::process::exit(1);
        }
    };
    // 走统一的 CandidateFrame：真实拼音、页码与总页数都要带上，
    // 首行拼音、1 / N 与左右箭头才能在实际布局里验证。
    let frame = popup::CandidateFrame {
        preedit: e.preedit.clone(),
        cands,
        selected: 0,
        page_index: page,
        page_count,
        has_prev,
        has_next,
        mode: popup::Mode::Zh,
    };
    let (w, h, _, insets) = ui.render_frame(&frame);
    match ui.write_bmp(path, true) {
        Ok(()) => {
            let fw = (insets.left as f32 * scale).round() as i32;
            let ft = (insets.top as f32 * scale).round() as i32;
            let fr = (insets.right as f32 * scale).round() as i32;
            let fb = (insets.bottom as f32 * scale).round() as i32;
            println!(
                "已写出 {path}  {w}x{h} 物理像素 (scale={:.2}, Slint 软件渲染)  阴影边距 逻辑({}/{}/{}/{}) 物理({fw}/{ft}/{fr}/{fb})  形态 {}（{} 列）  主题 {}  拼音 {:?}  第 {}/{} 页  候选 {} 条",
                ui.scale(),
                insets.left,
                insets.top,
                insets.right,
                insets.bottom,
                style.layout.name(),
                style.cols,
                style.theme.name.as_str(),
                e.preedit,
                page + 1,
                page_count,
                frame.cands.len()
            );
        }
        Err(e) => eprintln!("写 BMP 失败: {e}"),
    }
}

/// 中英切换提示的离屏探针：不接合成器，只写 BMP 供肉眼校验。
pub(crate) fn osd_probe(path: &str, label: &str, scale: f32, style: &popup::Style) {
    let mut ui = match ui_slint::SlintUi::new(scale, style) {
        Some(u) => u,
        None => {
            eprintln!("Slint 平台初始化失败（可能测试进程里已有平台）");
            std::process::exit(1);
        }
    };
    let (w, h, _, insets) = ui.render_osd(label);
    if w <= 0 || h <= 0 {
        eprintln!("提示为空：{label:?}");
        std::process::exit(1);
    }
    match ui.write_bmp(path, true) {
        Ok(()) => println!(
            "已写出 {path}  {w}x{h} 物理像素 (scale={:.2}, Slint 软件渲染)  阴影边距 逻辑({}/{}/{}/{})  标签 {label:?}",
            ui.scale(),
            insets.left,
            insets.top,
            insets.right,
            insets.bottom
        ),
        Err(e) => eprintln!("写 BMP 失败: {e}"),
    }
}

/// 解码性能：与 C 版同口径（每组 2000 次，含逐键重算）
pub(crate) fn bench(variant: zh::Variant) {
    use std::time::Instant;

    dict::init();
    let cases = [
        "n",
        "ni",
        "nih",
        "nihao",
        "woshiyigexuesheng",
        "jintiantianqihenhaowoxiangchuquwanwan",
        "zhonghuarenmingongheguo",
    ];

    let t0 = Instant::now();
    let mut e = Engine::new();
    e.set_variant(variant);
    println!(
        "首次载入词库（含一次引擎构造）: {:.2} ms",
        t0.elapsed().as_secs_f64() * 1000.0
    );
    println!(
        "输出形态: {}（繁体会在候选输出环节多做一次查表转换）",
        variant.label()
    );

    for case in cases {
        let iters = if case.len() <= 5 {
            2000
        } else if case.len() <= 20 {
            300
        } else {
            100
        };
        let t0 = Instant::now();
        for _ in 0..iters {
            e.reset();
            for c in case.chars() {
                e.push_char(c);
            }
        }
        let ms = t0.elapsed().as_secs_f64() * 1000.0 / iters as f64;
        println!(
            "{:<42} len={:<2}  {:.3} ms/次  候选={}  首选={}",
            case,
            case.len(),
            ms,
            e.cands.len(),
            e.cands.first().map(|s| s.as_str()).unwrap_or("-")
        );
    }
    println!("词条 {} 条", dict::word_count());

    let n = 20000;
    let mut hits = Vec::with_capacity(8);
    for (label, key) in [
        ("exact(\"n\") 单字母", "n"),
        ("exact(\"ni\") 双字母", "ni"),
        ("exact(\"nihao\") 整词", "nihao"),
        ("prefix(\"n\",3)", "n"),
        ("initials(\"nh\")", "nh"),
    ] {
        let t0 = Instant::now();
        for _ in 0..n {
            match label.split('(').next().unwrap() {
                "prefix" => dict::prefix_into(key, 3, 4, variant, &mut hits),
                "initials" => dict::initials_into(key, 4, variant, &mut hits),
                _ => dict::exact_into(key, 4, variant, &mut hits),
            }
        }
        let us = t0.elapsed().as_secs_f64() * 1e6 / n as f64;
        println!("  {label:<22} {us:>7.3} μs/次  命中 {}", hits.len());
    }
}

/// 解析一份 XKB keymap 文本并抽查几个键，用于调 keymap 解析器
pub(crate) fn keymap_test(path: &str) {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("读不到 {path}: {e}");
            std::process::exit(1);
        }
    };
    match Keymap::parse(&text) {
        Some(k) => {
            println!("解析成功：{} 键", k.count());
            for (code, name) in [
                (1u32, "Esc"),
                (14, "BackSpace"),
                (16, "q"),
                (30, "a"),
                (28, "Enter"),
                (57, "Space"),
                (51, "comma"),
            ] {
                println!(
                    "  {name:<10} evdev={code:<3} 无修饰={:#06x} shift={:#06x}",
                    k.sym(code, 0),
                    k.sym(code, keymap::MASK_SHIFT)
                );
            }
        }
        None => println!("解析失败"),
    }
}

/// 打印某拼音串的候选与解码代价
pub(crate) fn query(input: &str, variant: zh::Variant, english: bool) {
    if english {
        let mut e = en::EnEngine::new();
        for ch in input.chars() {
            e.push_char(ch, 9);
        }
        println!("前缀: {}  形态: 英文/{}", e.preedit(), e.case_mode_label());
        for (i, c) in e.cands.iter().enumerate() {
            println!("{}. {c}", i + 1);
        }
        return;
    }
    dict::init();
    let mut e = Engine::new();
    e.set_variant(variant);
    for c in input.chars() {
        e.push_char(c);
    }
    println!("拼音: {}  形态: {}", e.preedit, variant.label());
    println!("候选: {}", e.cands.len());
    for (i, c) in e.cands.iter().enumerate() {
        println!("  {}. {:<24} cost={:.2}", i + 1, c, e.cost[i]);
    }
}

/// 枚举合成器提供的全局对象，用来验证 wire 层
pub(crate) fn probe() {
    let mut c = match Conn::connect() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("错误: {e}");
            std::process::exit(1);
        }
    };
    let reg = c.alloc_id();
    let cb = c.alloc_id();
    proto::get_registry(&mut c, reg).expect("发 get_registry 失败");
    proto::sync(&mut c, cb).expect("发 sync 失败");

    let mut done = false;
    for _ in 0..50 {
        if c.wait(500).is_err() || c.fill().is_err() {
            break;
        }
        while let Some(mut m) = c.next_msg() {
            if m.obj == reg && m.opcode == 0 {
                let name = m.args.u32();
                let iface = m.args.string().unwrap_or_default();
                let ver = m.args.u32();
                println!("global  name={name:<3} {iface} v{ver}");
            } else if m.obj == cb && m.opcode == 0 {
                println!("-- sync 完成 --");
                done = true;
            } else if m.obj == DISPLAY_ID && m.opcode == 0 {
                let obj = m.args.u32();
                let code = m.args.u32();
                let msg = m.args.string().unwrap_or_default();
                eprintln!("协议错误: obj={obj} code={code} {msg}");
                std::process::exit(1);
            }
        }
        if done {
            break;
        }
    }
    if !done {
        eprintln!("未收到 sync 完成事件");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_cli_overrides_reads_style_flags() {
        let args: Vec<String> = [
            "--popup",
            "vertical",
            "--popup-cols",
            "4",
            "--theme",
            "dark",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let o = parse_cli_overrides(&args);
        assert_eq!(o.layout, Some(popup::Layout::Vertical));
        assert_eq!(o.cols, Some(4));
        assert_eq!(o.theme.as_ref().map(|t| t.dark), Some(true));

        let empty = parse_cli_overrides(&[]);
        assert_eq!(empty, config::CliOverrides::default());
    }
}
