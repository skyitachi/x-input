mod app_hooks;
mod app_name;
mod cli;
mod fcitx_dbus;
mod ibus;
mod layer_popup;
mod settings;
mod single_instance;
mod ui_slint;
mod wayland;
mod x11_popup;

// 核心引擎已迁入 xime-core；桥接回 crate 根，保持主包内既有 `crate::*` 引用零改动。
pub(crate) use xime_core::{
    app_mode, config, data, dict, emoji, emoji_vec, en, engine, font, keymap, learning, popup,
    render, session, zh,
};

// 底层 Wayland 模块已迁入 xime-wl；这里桥接回 crate 根，保持主包内既有
// `crate::wire` / `crate::proto` / `crate::shm` 引用零改动。
pub(crate) use xime_wl::{proto, shm, wire};

use wayland::Xime;

/// 纯函数：当前会话是否应该跳过 Wayland 前端。
///
/// 没有 Wayland 席位（无 `WAYLAND_DISPLAY` / `WAYLAND_SOCKET`），或桌面是
/// GNOME/Unity（Mutter 不实现 `zwp_input_method_v2`）时，`--both` 退化为纯 DBus。
fn should_skip_wayland_env(
    wayland_display: Option<&str>,
    wayland_socket: Option<&str>,
    desktop: Option<&str>,
) -> bool {
    let present = |v: Option<&str>| v.is_some_and(|s| !s.trim().is_empty());
    if !present(wayland_display) && !present(wayland_socket) {
        return true;
    }
    let desktop = desktop.unwrap_or("").to_ascii_lowercase();
    desktop.contains("gnome") || desktop.contains("unity")
}

fn should_skip_wayland() -> bool {
    let display = std::env::var("WAYLAND_DISPLAY").ok();
    let socket = std::env::var("WAYLAND_SOCKET").ok();
    let desktop = std::env::var("XDG_CURRENT_DESKTOP").ok();
    should_skip_wayland_env(display.as_deref(), socket.as_deref(), desktop.as_deref())
}

/// Wayland 前端退出后的收尾：若同进程 DBus 前端还活着，继续守候它；
/// 否则按 `wayland_failed` 决定退出码。
fn wait_for_dbus(handle: Option<fcitx_dbus::DbusHandle>, wayland_failed: bool) {
    if let Some(h) = handle {
        if h.owned && !h.join.is_finished() {
            eprintln!("xime: Wayland 前端已退出，已释放单实例锁，继续守候同进程 DBus 前端");
            match h.join.join() {
                Ok(Ok(())) => return,
                Ok(Err(e)) => {
                    eprintln!("xime: DBus 前端退出: {e}");
                    std::process::exit(1);
                }
                Err(_) => {
                    eprintln!("xime: DBus 线程异常退出");
                    std::process::exit(1);
                }
            }
        }
        let _ = h.join.join();
    }
    if wayland_failed {
        std::process::exit(1);
    }
}

/// `xime --both`：单进程同时运行 Wayland 与 fcitx5 DBus 前端。
#[allow(clippy::too_many_arguments)]
fn run_both(
    inline_cands: bool,
    verbose: bool,
    config: std::sync::Arc<config::ConfigStore>,
    variant: zh::Variant,
    english: bool,
    en_passthrough: bool,
    args: Vec<String>,
    use_slint: bool,
    fe: wayland::Frontend,
) {
    let global = if english {
        session::Global::with_initial(false, variant, verbose, "xime")
    } else {
        session::Global::new(variant, verbose, "xime")
    };
    app_name::start_service(verbose);

    // 分支 A：没有 Wayland 席位 / GNOME。不拿 xime.lock，直接当纯 DBus 守护。
    if should_skip_wayland() {
        eprintln!("xime: 没有可用的 Wayland 席位，--both 退化为纯 DBus 前端");
        if let Err(e) = fcitx_dbus::run_with_global(global, variant, config, true, None) {
            eprintln!("xime: {e}");
            std::process::exit(1);
        }
        return;
    }

    // 分支 B：尝试拿 Wayland 席位锁。
    let lock = match single_instance::try_lock_guard() {
        Some(g) => g,
        None => {
            // 已有 Wayland 实例：尝试只补 DBus 半边。服务名若也被占，线程会自行退出。
            match fcitx_dbus::spawn_in_process(global, variant, config.clone()) {
                Some(h) if h.owned => {
                    eprintln!("xime: Wayland 前端已由另一实例持有，本进程只接管 DBus");
                    match h.join.join() {
                        Ok(Ok(())) => {}
                        Ok(Err(e)) => eprintln!("xime: DBus 前端退出: {e}"),
                        Err(_) => eprintln!("xime: DBus 线程异常退出"),
                    }
                }
                Some(h) => {
                    let _ = h.join.join();
                    eprintln!("xime: 已有实例在运行，退出（运行中切换输入法用 xime-switch）");
                }
                None => eprintln!("xime: 已有实例在运行，退出"),
            }
            return;
        }
    };

    // DBus 先起：它只抢服务名，不会碰 Wayland 连接；失败也不影响主线程。
    let dbus = fcitx_dbus::spawn_in_process(global.clone(), variant, config.clone());

    let mut x = match Xime::new(
        inline_cands,
        verbose,
        config,
        global.clone(),
        en_passthrough,
        args,
        use_slint,
        fe,
    ) {
        Some(x) => x,
        None => {
            drop(lock);
            wait_for_dbus(dbus, true);
            return;
        }
    };

    let result = x.run();
    let no_seat = x.no_seat;
    if let Err(e) = &result {
        eprintln!("xime: {e}");
    }
    if no_seat {
        eprintln!("xime: 没有拿到输入法席位");
    }
    // 先放锁：Wayland 前端退出后，KWin 可能立刻拉起新实例。
    drop(lock);
    wait_for_dbus(dbus, result.is_err() || no_seat);
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // 进程级唯一配置真相源；Phase 2 会把它传给 Wayland / DBus / popup 线程。
    let config_store = config::ConfigStore::load(cli::parse_cli_overrides(&args));
    let style = config_store.style();
    let variant = cli::parse_variant(&args);
    let english = args.iter().any(|a| a == "--en");

    if args.iter().any(|a| a == "--help" || a == "-h") {
        cli::usage();
        return;
    }
    if args.iter().any(|a| a == "--version") {
        println!("xime {}", cli::VERSION);
        return;
    }
    if let Some(pos) = args.iter().position(|a| a == "--settings") {
        let rest = &args[pos + 1..];
        let mode = if rest.iter().any(|a| a == "--print-theme") {
            settings::Mode::PrintTheme
        } else if rest.iter().any(|a| a == "--print") {
            settings::Mode::Print
        } else if rest.iter().any(|a| a == "--set") {
            let mut pairs = Vec::new();
            let mut it = rest.iter();
            while let Some(a) = it.next() {
                if a != "--set" {
                    continue;
                }
                match it.next().and_then(|kv| kv.split_once('=')) {
                    Some((k, v)) => pairs.push((k.to_string(), v.to_string())),
                    None => {
                        eprintln!("xime: --set 要写成 id=value（可重复）");
                        std::process::exit(2);
                    }
                }
            }
            settings::Mode::Set(pairs)
        } else {
            settings::Mode::Gui
        };
        if let Err(e) = settings::run(mode) {
            eprintln!("xime: {e}");
            std::process::exit(1);
        }
        return;
    }
    if args.iter().any(|a| a == "--clear-app-modes") {
        app_mode::clear();
        println!("按应用记住的输入法状态已清空（下次聚焦将回到 [apps] 规则或全局默认）");
        return;
    }
    if args.iter().any(|a| a == "--app-modes") {
        match app_mode::path() {
            Some(p) => println!("按应用记忆 {}", p.display()),
            None => println!("按应用记忆（找不到 XDG_STATE_HOME / HOME）"),
        }
        let cfg = config::Settings::load();
        if cfg.apps.is_empty() {
            println!(
                "  （[apps] 未配置规则；在 ~/.config/xime/config.ini 加 [apps] 段，如 konsole=en）"
            );
        } else {
            println!("  [apps] 规则：");
            for r in &cfg.apps {
                println!(
                    "    {:<20} -> {}",
                    r.pattern,
                    if r.chinese { "中文" } else { "英文" }
                );
            }
        }
        println!("  （切换时自动写入，切换后的结果下次聚焦生效）");
        let memo = app_mode::entries();
        if memo.is_empty() {
            println!("  （还没有记住任何应用；在某个应用里用 Ctrl+Space / Shift 切过后就会出现）");
        } else {
            println!("  已记住：");
            for (prog, zh) in &memo {
                println!("    {:<20} {}", prog, if *zh { "中文" } else { "英文" });
            }
        }
        let probe = ["konsole", "workbuddy", "code", "code-insiders", "kate"];
        let hits: Vec<(&str, &str)> = probe
            .iter()
            .filter_map(|p| {
                cfg.app_default(p)
                    .map(|zh| (*p, if zh { "中文" } else { "英文" }))
            })
            .collect();
        if !hits.is_empty() {
            println!("  自检（常见程序名命中情况）：");
            for (p, m) in hits {
                println!("    {p:<16} -> {m}");
            }
        }
        return;
    }
    if args.iter().any(|a| a == "--app-name") {
        match cli::flag_value(&args, "--watch") {
            Some(v) => cli::app_name_watch(v.parse().unwrap_or(6)),
            None => cli::app_name_probe(),
        }
        return;
    }
    if args.iter().any(|a| a == "--install-app-hooks") {
        app_hooks::install(args.iter().any(|a| a == "--verbose"));
        return;
    }
    if args.iter().any(|a| a == "--uninstall-app-hooks") {
        app_hooks::uninstall();
        return;
    }
    if let Some(i) = args.iter().position(|a| a == "--add-word") {
        let Some(key) = args.get(i + 1) else {
            eprintln!("xime: --add-word 需要 KEY 和 VALUE");
            std::process::exit(2);
        };
        let Some(value) = args.get(i + 2) else {
            eprintln!("xime: --add-word 需要 KEY 和 VALUE");
            std::process::exit(2);
        };
        let weight = args
            .get(i + 3)
            .and_then(|s| s.parse::<u32>().ok())
            .unwrap_or(learning::DEFAULT_USER_WEIGHT);
        learning::init();
        if learning::record_user_word(key, value, weight) {
            println!("已写入用户词：{key} -> {value}（权重 {weight}）");
        } else {
            eprintln!("写入失败：KEY 必须是小写拼音，VALUE 不能为空");
            std::process::exit(2);
        }
        return;
    }
    if let Some(i) = args.iter().position(|a| a == "--del-word") {
        let Some(key) = args.get(i + 1) else {
            eprintln!("xime: --del-word 需要 KEY 和 VALUE");
            std::process::exit(2);
        };
        let Some(value) = args.get(i + 2) else {
            eprintln!("xime: --del-word 需要 KEY 和 VALUE");
            std::process::exit(2);
        };
        learning::init();
        let existed = learning::delete_user_word(key, value);
        println!(
            "{}",
            if existed {
                format!("已删除用户词：{key} -> {value}")
            } else {
                format!("日志里没有该用户词（仍已记录删除墓碑）：{key} -> {value}")
            }
        );
        return;
    }
    if args.iter().any(|a| a == "--clear-history") {
        learning::init();
        let ok = learning::clear();
        println!(
            "{}",
            if ok {
                "学习日志已清空"
            } else {
                "清空失败：没有可写的状态目录"
            }
        );
        return;
    }
    if args.iter().any(|a| a == "--clear-typos") {
        learning::init();
        let ok = learning::clear_typos();
        println!(
            "{}",
            if ok {
                "错拼学习与抑制记录已清空"
            } else {
                "清空失败：没有可写的状态目录"
            }
        );
        return;
    }
    if let Some(i) = args.iter().position(|a| a == "--unsuppress-typo") {
        let Some(input) = args.get(i + 1) else {
            eprintln!("xime: --unsuppress-typo 需要输入串");
            std::process::exit(2);
        };
        learning::init();
        if learning::unsuppress_typo(input) {
            println!("已写入解除抑制墓碑：{input}");
        } else {
            eprintln!("写入失败：输入串必须为 2~32 位小写拼音");
            std::process::exit(2);
        }
        return;
    }
    if args.iter().any(|a| a == "--history") {
        learning::init();
        let all = learning::top(usize::MAX);
        match learning::path() {
            Some(p) => println!("学习日志 {}（{} 条选词）", p.display(), all.len()),
            None => println!("学习日志（找不到 XDG_STATE_HOME / HOME）"),
        }
        if all.is_empty() {
            println!("  （还没有记录。上屏几个词再看。）");
        } else {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            for (i, (text, count, last)) in all.iter().take(20).enumerate() {
                let days = now.saturating_sub(*last) / 86_400;
                let when = if days == 0 {
                    "今天".to_string()
                } else {
                    format!("{days} 天前")
                };
                println!("{:>2}. {:>6} 次  {when:<8} {text}", i + 1, count);
            }
            if all.len() > 20 {
                println!("  …… 另有 {} 条", all.len() - 20);
            }
        }
        let (uw, bg, tg) = learning::summary();
        let (typo_pairs, typo_suppressed) = learning::typo_summary();
        println!("用户词 {uw} 条，个人 bigram {bg} 条，个人 trigram {tg} 条");
        println!("错拼对 {typo_pairs} 条，原样抑制 {typo_suppressed} 条");
        return;
    }

    // 两个前端都要加载学习日志：Wayland 侧供候选提频/个人上下文，DBus 侧同理。
    learning::init();

    if args.iter().any(|a| a == "--bench") {
        cli::bench(variant);
        return;
    }
    if let Some(i) = args.iter().position(|a| a == "--keymap-test") {
        let path = args
            .get(i + 1)
            .map(|s| s.as_str())
            .unwrap_or("/tmp/keymap.txt");
        cli::keymap_test(path);
        return;
    }
    if let Some(i) = args.iter().position(|a| a == "--query") {
        if let Some(q) = args.get(i + 1) {
            cli::query(q, variant, english);
            return;
        }
    }
    if let Some(i) = args.iter().position(|a| a == "--render-test") {
        let path = args
            .get(i + 1)
            .map(|s| s.as_str())
            .unwrap_or("/tmp/popup.bmp");
        let input = args.get(i + 2).map(|s| s.as_str()).unwrap_or("nihao");
        let page = args
            .get(i + 3)
            .and_then(|s| s.parse::<usize>().ok())
            .unwrap_or(0);
        cli::render_test(path, input, page, &style, variant, english);
        return;
    }
    if let Some(i) = args.iter().position(|a| a == "--ui-probe") {
        let path = args
            .get(i + 1)
            .map(|s| s.as_str())
            .unwrap_or("/tmp/slint.bmp");
        let input = args.get(i + 2).map(|s| s.as_str()).unwrap_or("你好");
        let scale = args
            .get(i + 3)
            .and_then(|s| s.parse::<f32>().ok())
            .unwrap_or(1.0);
        let page = args
            .get(i + 4)
            .and_then(|s| s.parse::<usize>().ok())
            .unwrap_or(0);
        cli::ui_probe(path, input, scale, page, &style);
        return;
    }
    if let Some(i) = args.iter().position(|a| a == "--osd-probe") {
        let path = args
            .get(i + 1)
            .map(|s| s.as_str())
            .unwrap_or("/tmp/osd.bmp");
        let label = args.get(i + 2).map(|s| s.as_str()).unwrap_or("EN");
        let scale = args
            .get(i + 3)
            .and_then(|s| s.parse::<f32>().ok())
            .unwrap_or(1.0);
        cli::osd_probe(path, label, scale, &style);
        return;
    }
    if args.iter().any(|a| a == "--popup-x11-test") {
        cli::popup_x11_test(&args, style.clone());
        return;
    }
    if args.iter().any(|a| a == "--popup-layer-test") {
        cli::popup_layer_test(&args, style.clone());
        return;
    }
    if args.iter().any(|a| a == "--probe") {
        cli::probe();
        return;
    }
    if args.iter().any(|a| a == "--dbus") {
        let verbose = args.iter().any(|a| a == "--verbose");
        if let Err(e) = fcitx_dbus::run(variant, verbose, config_store.clone()) {
            eprintln!("xime: {e}");
            std::process::exit(1);
        }
        return;
    }
    if args.iter().any(|a| a == "--ibus") {
        let verbose = args.iter().any(|a| a == "--verbose");
        if let Err(e) = ibus::run(variant, verbose) {
            eprintln!("xime: {e}");
            std::process::exit(1);
        }
        return;
    }
    if args.iter().any(|a| a == "--check") {
        cli::check(variant);
        return;
    }
    if args.iter().any(|a| a == "--list-themes") {
        cli::list_themes();
        return;
    }
    if args.iter().any(|a| a == "--dump-theme") {
        cli::dump_theme(&style);
        return;
    }

    let inline_cands = args.iter().any(|a| a == "--inline-candidates");
    let verbose = args.iter().any(|a| a == "--verbose");

    let en_completion = args.iter().any(|a| a == "--en-completion");
    let en_passthrough = args.iter().any(|a| a == "--en-passthrough") || !en_completion;
    let use_slint = !args.iter().any(|a| a == "--legacy-ui");

    if args.iter().any(|a| a == "--both") {
        run_both(
            inline_cands,
            verbose,
            config_store.clone(),
            variant,
            english,
            en_passthrough,
            args.clone(),
            use_slint,
            cli::parse_frontend(&args),
        );
        return;
    }

    // 守卫活到 main 结束；Wayland 前端退出后若退化为纯 DBus，会在 `--both`
    // 分支里显式 drop 它，把席位让给随后由 KWin 拉起的实例。
    let _lock = match single_instance::try_lock_guard() {
        Some(g) => g,
        None => {
            eprintln!("xime: 已有实例在运行，退出（运行中切换输入法用 xime-switch）");
            std::process::exit(0);
        }
    };

    app_name::start_service(verbose);

    let global = if english {
        session::Global::with_initial(false, variant, verbose, "xime")
    } else {
        session::Global::new(variant, verbose, "xime")
    };
    let mut x = match Xime::new(
        inline_cands,
        verbose,
        config_store.clone(),
        global,
        en_passthrough,
        args.clone(),
        use_slint,
        cli::parse_frontend(&args),
    ) {
        Some(x) => x,
        None => std::process::exit(1),
    };
    if let Err(e) = x.run() {
        eprintln!("xime: {e}");
        std::process::exit(1);
    }
    if x.no_seat {
        std::process::exit(1);
    }
}

#[cfg(test)]
mod main_tests {
    use super::should_skip_wayland_env;

    #[test]
    fn should_skip_wayland_detects_x11_and_gnome() {
        // 无 Wayland 席位：X11 / 纯 DBus
        assert!(should_skip_wayland_env(None, None, None));
        assert!(should_skip_wayland_env(Some("   "), None, Some("KDE")));
        // GNOME / Unity：Mutter 不实现 zwp_input_method_v2
        assert!(should_skip_wayland_env(
            Some("wayland-0"),
            None,
            Some("GNOME")
        ));
        assert!(should_skip_wayland_env(
            None,
            Some("5"),
            Some("ubuntu:GNOME")
        ));
        assert!(should_skip_wayland_env(
            Some("wayland-1"),
            None,
            Some("Unity")
        ));
        // 正常 Wayland 桌面
        assert!(!should_skip_wayland_env(
            Some("wayland-0"),
            None,
            Some("KDE")
        ));
        assert!(!should_skip_wayland_env(None, Some("5"), Some("Hyprland")));
        assert!(!should_skip_wayland_env(Some("wayland-0"), None, None));
    }
}
