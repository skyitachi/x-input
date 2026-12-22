//! 桌面探测 + 原生感令牌。
//!
//! # 为什么是「令牌」而不是「原生控件」
//!
//! 四个桌面的原生工具包互斥（GTK4/libadwaita、Qt/Kirigami、DTK），把它们
//! 都链进一个 musl 静态二进制里不现实。但「看起来像原生」并不需要原生控件，
//! 需要的是**同一套度量与配色规则**：Adwaita 的 12px 圆角、Breeze 的 4px
//! 圆角与 36px 行高、DDE 的 8px 圆角与 #0081ff，这些是数据。
//!
//! 所以这里把「桌面 → 一组数字」的映射收成 `Tokens`，颜色尽量**从系统配置
//! 里读**（KDE 的 kdeglobals、GNOME 的 gsettings），读不到才用该桌面的出厂
//! 预设。这样用户在系统里换了强调色、切了暗色，设置页也跟着变。
//!
//! 换 UI 框架时这一层完全复用：它只产出数字，不认识任何控件。

use std::path::PathBuf;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Desk {
    Kde,
    Gnome,
    Deepin,
    Hyprland,
    Sway,
    Other,
}

impl Desk {
    pub fn label(self) -> &'static str {
        match self {
            Desk::Kde => "KDE Plasma",
            Desk::Gnome => "GNOME",
            Desk::Deepin => "deepin",
            Desk::Hyprland => "Hyprland",
            Desk::Sway => "sway",
            Desk::Other => "通用",
        }
    }

    /// 从 `XDG_CURRENT_DESKTOP` 这类环境变量推断。值是冒号分隔的列表，
    /// 例如 `KDE`、`ubuntu:GNOME`、`Hyprland`、`Deepin`。
    pub(crate) fn detect() -> Desk {
        let raw = [
            "XDG_CURRENT_DESKTOP",
            "XDG_SESSION_DESKTOP",
            "DESKTOP_SESSION",
        ]
        .iter()
        .filter_map(|k| std::env::var(k).ok())
        .collect::<Vec<_>>()
        .join(":")
        .to_ascii_lowercase();
        if raw.contains("kde") || raw.contains("plasma") {
            Desk::Kde
        } else if raw.contains("deepin") || raw.contains("dde") {
            Desk::Deepin
        } else if raw.contains("hyprland") {
            Desk::Hyprland
        } else if raw.contains("sway") {
            Desk::Sway
        } else if raw.contains("gnome") || raw.contains("unity") || raw.contains("pantheon") {
            Desk::Gnome
        } else {
            Desk::Other
        }
    }
}

/// 颜色。用 u8 分量而不是打包的 u32：Slint 要 rgba、GTK 要 0..1 浮点、
/// Qt 要 QColor，从 u8 各自转一次最省事，也最不容易搞错字节序。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rgba {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Rgba {
    pub const fn rgb(r: u8, g: u8, b: u8) -> Rgba {
        Rgba { r, g, b, a: 255 }
    }

    /// 相对亮度（ITU-R BT.601），用来判断一个背景色算不算「深色」。
    pub fn luma(self) -> u32 {
        (self.r as u32 * 299 + self.g as u32 * 587 + self.b as u32 * 114) / 1000
    }

    /// 与另一个颜色按比例混合（`t=0` 全是 self，`t=1` 全是 other）。
    pub fn mix(self, other: Rgba, t: f32) -> Rgba {
        let f = |a: u8, b: u8| (a as f32 * (1.0 - t) + b as f32 * t).round() as u8;
        Rgba {
            r: f(self.r, other.r),
            g: f(self.g, other.g),
            b: f(self.b, other.b),
            a: 255,
        }
    }
}

/// 度量。全部是逻辑像素，Slint 会按缩放比放大。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Metrics {
    pub radius_window: f32,
    pub radius_card: f32,
    pub radius_control: f32,
    pub control_h: f32,
    pub row_h: f32,
    pub pad: f32,
    pub gap: f32,
    pub font_size: f32,
    pub title_size: f32,
    pub body_size: f32,
    pub border_w: f32,
    /// 标题栏高度。窗口是客户端装饰（自己画），所以这个值也由令牌给，
    /// 各桌面按自己的标题栏高度来：Breeze 细、Adwaita 厚、DDE 更厚。
    pub title_h: f32,
}

/// 一套完整的原生感令牌。
pub struct Tokens {
    pub desk: Desk,
    pub dark: bool,
    pub bg: Rgba,
    pub surface: Rgba,
    pub card: Rgba,
    pub text: Rgba,
    pub text_dim: Rgba,
    pub border: Rgba,
    pub accent: Rgba,
    pub accent_text: Rgba,
    /// 强调色悬停态。在这里算而不是让视图去 mix，是因为各 UI 框架的
    /// 混色函数对 gamma 的处理不一样，同一份令牌算一次最稳。
    pub accent_hover: Rgba,
    pub danger: Rgba,
    /// 成功/完成类状态文字（设置页底部状态条）。
    pub success: Rgba,
    /// 分段控件的底槽、行悬停底色。都在 Rust 侧算好，
    /// 免得在 Slint 里调颜色函数（那会让换后端时每个后端都要重算一遍）。
    pub track: Rgba,
    pub hover: Rgba,
    pub metrics: Metrics,
    /// 开关是不是胶囊形。Adwaita 是胶囊，Breeze 是圆角方块，
    /// 这个差别一眼就能看出「像不像本桌面的东西」。
    pub switch_capsule: bool,
    /// 令牌来源说明，`--settings --print-theme` 会打印，方便排查
    /// 「为什么我这里颜色不对」。
    pub source: String,
}

impl Tokens {
    /// 探测当前桌面并算出一套令牌。
    pub fn detect() -> Tokens {
        let desk = Desk::detect();
        let home = std::env::var_os("HOME").map(PathBuf::from);

        // 先找系统给的颜色，拿不到再退回该桌面的出厂预设
        let kde = home
            .as_ref()
            .and_then(|h| parse_kdeglobals(&h.join(".config/kdeglobals")));
        let mut dark = legacy_dark_guess(&kde).unwrap_or(false);
        let mut accent = None;
        let mut surface = None;
        let mut text = None;
        let mut source = String::new();

        match desk {
            Desk::Kde => {
                if let Some(k) = &kde {
                    accent = k.selection_bg;
                    surface = k.window_bg;
                    text = k.window_fg;
                    source.push_str("kdeglobals");
                }
            }
            Desk::Gnome => {
                if let Some(scheme) = gsettings("org.gnome.desktop.interface", "color-scheme") {
                    dark = scheme.contains("dark");
                    source.push_str("gsettings color-scheme");
                }
                if let Some(name) = gsettings("org.gnome.desktop.interface", "accent-color") {
                    accent = gnome_accent(&name);
                    if accent.is_some() {
                        source.push_str(" + accent-color");
                    }
                }
            }
            _ => {
                // Hyprland / sway / 未知桌面：GTK 主题是最接近「系统一致」的来源
                if let Some(g) = home.as_ref().and_then(|h| parse_gtk_settings(h)) {
                    dark = g.1.or(g.2).unwrap_or(dark);
                    source.push_str("gtk settings.ini");
                }
            }
        }

        if source.is_empty() {
            source.push_str("内置预设（没读到系统配置）");
        }
        // KDE 的暗色也可以从 gsettings/GTK 侧兜底（KDE 用户常常两边一致）
        if desk == Desk::Kde && !source.contains("kdeglobals") {
            if let Some(s) = gsettings("org.gnome.desktop.interface", "color-scheme") {
                dark = s.contains("dark");
            }
        }

        Tokens::compose(desk, dark, accent, surface, text, source)
    }

    /// 用给定参数组一套令牌。拆出来是为了能单测：测试不该依赖跑在哪个桌面上。
    fn compose(
        desk: Desk,
        dark: bool,
        accent: Option<Rgba>,
        surface: Option<Rgba>,
        text: Option<Rgba>,
        source: String,
    ) -> Tokens {
        // 各桌面的出厂预设。这些数字来自各自的默认主题：
        // Adwaita 的窗口圆角 12 / 卡片 12 / 控件 6，行高 48；
        // Breeze 的圆角 4、行高 36；DDE 圆角 8、强调色 #0081ff。
        let (metrics, default_accent, capsule) = match desk {
            Desk::Kde => (
                Metrics {
                    radius_window: 4.0,
                    radius_card: 4.0,
                    radius_control: 4.0,
                    control_h: 28.0,
                    row_h: 36.0,
                    pad: 12.0,
                    gap: 10.0,
                    font_size: 13.5,
                    title_size: 17.0,
                    body_size: 12.0,
                    border_w: 1.0,
                    title_h: 30.0,
                },
                Rgba::rgb(61, 174, 233),
                false,
            ),
            Desk::Gnome => (
                Metrics {
                    radius_window: 12.0,
                    radius_card: 12.0,
                    radius_control: 6.0,
                    control_h: 32.0,
                    row_h: 48.0,
                    pad: 18.0,
                    gap: 12.0,
                    font_size: 14.0,
                    title_size: 19.0,
                    body_size: 12.5,
                    border_w: 1.0,
                    title_h: 46.0,
                },
                Rgba::rgb(53, 132, 228),
                true,
            ),
            Desk::Deepin => (
                Metrics {
                    radius_window: 8.0,
                    radius_card: 8.0,
                    radius_control: 6.0,
                    control_h: 30.0,
                    row_h: 40.0,
                    pad: 14.0,
                    gap: 10.0,
                    font_size: 14.0,
                    title_size: 18.0,
                    body_size: 12.0,
                    border_w: 1.0,
                    title_h: 38.0,
                },
                Rgba::rgb(0, 129, 255),
                false,
            ),
            // 平铺合成器没有统一设计语言，套 Adwaita 的度量最不容易出错
            Desk::Hyprland | Desk::Sway | Desk::Other => (
                Metrics {
                    radius_window: 10.0,
                    radius_card: 10.0,
                    radius_control: 6.0,
                    control_h: 32.0,
                    row_h: 44.0,
                    pad: 16.0,
                    gap: 12.0,
                    font_size: 14.0,
                    title_size: 18.0,
                    body_size: 12.5,
                    border_w: 1.0,
                    title_h: 40.0,
                },
                Rgba::rgb(53, 132, 228),
                true,
            ),
        };

        let accent = accent.unwrap_or(default_accent);

        // 背景与文字：优先用系统给的，缺了就按明暗套一组中性色。
        // 深色不用纯黑（#000 在 OLED 上边缘发灰，各家原生也都不用），
        // 浅色不用纯白（跟白色卡片叠在一起分不清层次）。
        let (bg, card, fg) = if dark {
            (
                Rgba::rgb(27, 29, 34),
                Rgba::rgb(38, 41, 47),
                Rgba::rgb(235, 236, 240),
            )
        } else {
            (
                Rgba::rgb(244, 246, 249),
                Rgba::rgb(255, 255, 255),
                Rgba::rgb(28, 30, 34),
            )
        };
        let surface = surface.unwrap_or(bg);
        let text = text.unwrap_or(fg);

        // 次要文字：往背景方向退 40%，比直接给个灰色更贴合当前底色
        let text_dim = text.mix(surface, 0.42);
        // 边框：往文字方向退 82%，深浅主题都自然
        let border = text.mix(surface, 0.82);
        // 强调色上的文字：强调色够深就用白字，浅色强调色（如黄）用深字
        let accent_text = if accent.luma() > 170 {
            Rgba::rgb(20, 20, 20)
        } else {
            Rgba::rgb(255, 255, 255)
        };
        let danger = if dark {
            Rgba::rgb(240, 110, 110)
        } else {
            Rgba::rgb(198, 46, 46)
        };
        let success = if dark {
            Rgba::rgb(126, 200, 132)
        } else {
            Rgba::rgb(38, 130, 70)
        };
        // 悬停态往白/黑方向挪 12%，深浅主题同一个系数就够了
        let accent_hover = accent.mix(
            if dark {
                Rgba::rgb(255, 255, 255)
            } else {
                Rgba::rgb(0, 0, 0)
            },
            0.12,
        );
        // 底槽与悬停：都往文字方向退一点点。深浅主题用同一套系数，
        // 因为退的基准是当前底色而不是固定灰阶。
        let track = text.mix(surface, 0.92);
        let hover = text.mix(surface, 0.95);

        Tokens {
            desk,
            dark,
            bg: surface,
            surface: surface.mix(if dark { card } else { bg }, 0.5),
            card,
            text,
            text_dim,
            border,
            accent,
            accent_text,
            accent_hover,
            danger,
            success,
            track,
            hover,
            metrics,
            switch_capsule: capsule,
            source,
        }
    }
}

// ---------------------------------------------------------------------------
// 系统配置读取
// ---------------------------------------------------------------------------

struct KdeColors {
    window_bg: Option<Rgba>,
    window_fg: Option<Rgba>,
    selection_bg: Option<Rgba>,
}

/// 解析 kdeglobals 里用得到的三个颜色。
///
/// KDE 的颜色是十进制 `r,g,b`（不是十六进制），这是 Plasma 的 KConfig 约定。
fn parse_kdeglobals(path: &std::path::Path) -> Option<KdeColors> {
    let text = std::fs::read_to_string(path).ok()?;
    let mut cur = String::new();
    let mut out = KdeColors {
        window_bg: None,
        window_fg: None,
        selection_bg: None,
    };
    for raw in text.lines() {
        let line = raw.trim();
        if let Some(rest) = line.strip_prefix('[') {
            if let Some(end) = rest.find(']') {
                cur = rest[..end].trim().to_ascii_lowercase();
            }
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let key = k.trim();
        let val = v.trim();
        match (cur.as_str(), key) {
            ("colors:window", "BackgroundNormal") => out.window_bg = parse_kde_color(val),
            ("colors:window", "ForegroundNormal") => out.window_fg = parse_kde_color(val),
            ("colors:selection", "BackgroundNormal") => out.selection_bg = parse_kde_color(val),
            _ => {}
        }
    }
    Some(out)
}

fn parse_kde_color(s: &str) -> Option<Rgba> {
    let parts: Vec<u8> = s.split(',').filter_map(|p| p.trim().parse().ok()).collect();
    match parts.len() {
        3 => Some(Rgba::rgb(parts[0], parts[1], parts[2])),
        4 => Some(Rgba {
            r: parts[1],
            g: parts[2],
            b: parts[3],
            a: parts[0],
        }),
        _ => None,
    }
}

/// 用窗口背景的亮度判断是不是暗色主题。比读主题名可靠——
/// 主题名是 `BreezeDark` 还是 `Breeze-Dark` 各发行版写法不一。
fn legacy_dark_guess(k: &Option<KdeColors>) -> Option<bool> {
    let bg = k.as_ref()?.window_bg?;
    Some(bg.luma() < 128)
}

/// 返回 (主题名, prefer_dark, 是否是暗色主题名)
fn parse_gtk_settings(home: &std::path::Path) -> Option<(String, Option<bool>, Option<bool>)> {
    for rel in [
        ".config/gtk-4.0/settings.ini",
        ".config/gtk-3.0/settings.ini",
    ] {
        let Ok(text) = std::fs::read_to_string(home.join(rel)) else {
            continue;
        };
        let mut theme = String::new();
        let mut prefer_dark = None;
        for raw in text.lines() {
            let line = raw.trim();
            let Some((k, v)) = line.split_once('=') else {
                continue;
            };
            match k.trim() {
                "gtk-theme-name" => theme = v.trim().to_string(),
                "gtk-application-prefer-dark-theme" => {
                    prefer_dark = Some(matches!(v.trim(), "1" | "true" | "True"))
                }
                _ => {}
            }
        }
        let dark_by_name = if theme.to_ascii_lowercase().contains("dark") {
            Some(true)
        } else {
            None
        };
        return Some((theme, prefer_dark, dark_by_name));
    }
    None
}

/// 调 gsettings 读一个键。GNOME 的值存在 dconf 的二进制库里，只能问它。
///
/// 失败就返回 `None` 而不是报错：非 GNOME 桌面本来就没装 gsettings，
/// 这不是异常情况。
fn gsettings(schema: &str, key: &str) -> Option<String> {
    let out = std::process::Command::new("gsettings")
        .args(["get", schema, key])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8_lossy(&out.stdout);
    // gsettings 输出带引号：'prefer-dark'
    Some(s.trim().trim_matches('\'').to_string())
}

/// GNOME 47 起强调色是九选一的枚举，映射到 Adwaita 的实际取值。
fn gnome_accent(name: &str) -> Option<Rgba> {
    Some(match name {
        "blue" => Rgba::rgb(53, 132, 228),
        "teal" => Rgba::rgb(33, 144, 164),
        "green" => Rgba::rgb(58, 148, 74),
        "yellow" => Rgba::rgb(200, 136, 0),
        "orange" => Rgba::rgb(237, 91, 0),
        "red" => Rgba::rgb(230, 45, 66),
        "pink" => Rgba::rgb(213, 97, 153),
        "purple" => Rgba::rgb(145, 65, 172),
        "slate" => Rgba::rgb(111, 131, 150),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kde_color_is_decimal_rgb() {
        let c = parse_kde_color("61,174,233").unwrap();
        assert_eq!((c.r, c.g, c.b), (61, 174, 233));
        assert!(parse_kde_color("nope").is_none());
    }

    #[test]
    fn kde_dark_detected_by_luma() {
        let dark = KdeColors {
            window_bg: Some(Rgba::rgb(35, 38, 41)),
            window_fg: None,
            selection_bg: None,
        };
        assert_eq!(legacy_dark_guess(&Some(dark)), Some(true));
        let light = KdeColors {
            window_bg: Some(Rgba::rgb(239, 240, 241)),
            window_fg: None,
            selection_bg: None,
        };
        assert_eq!(legacy_dark_guess(&Some(light)), Some(false));
    }

    #[test]
    fn kde_metrics_are_tighter_than_gnome() {
        let kde = Tokens::compose(Desk::Kde, false, None, None, None, String::new());
        let gnome = Tokens::compose(Desk::Gnome, false, None, None, None, String::new());
        assert!(
            kde.metrics.row_h < gnome.metrics.row_h,
            "Breeze 行高应比 Adwaita 紧"
        );
        assert!(
            kde.metrics.radius_card < gnome.metrics.radius_card,
            "Breeze 圆角应更小"
        );
        assert!(!kde.switch_capsule, "Breeze 的开关不是胶囊");
        assert!(gnome.switch_capsule, "Adwaita 的开关是胶囊");
    }

    #[test]
    fn system_accent_overrides_default() {
        let custom = Rgba::rgb(1, 2, 3);
        let t = Tokens::compose(Desk::Kde, false, Some(custom), None, None, String::new());
        assert_eq!(t.accent, custom);
    }

    #[test]
    fn dark_tokens_are_actually_dark() {
        let t = Tokens::compose(Desk::Gnome, true, None, None, None, String::new());
        assert!(t.bg.luma() < 100, "深色背景应当够深");
        assert!(t.text.luma() > 150, "深色主题的文字应当够亮");
    }

    #[test]
    fn dim_text_sits_between_text_and_background() {
        // 深浅两个方向都要成立：次要文字应当落在正文与卡片底色之间，
        // 至于是偏亮还是偏暗，取决于当前是浅色还是深色主题。
        for dark in [false, true] {
            let t = Tokens::compose(Desk::Gnome, dark, None, None, None, String::new());
            let lo = t.text.luma().min(t.card.luma());
            let hi = t.text.luma().max(t.card.luma());
            let d = t.text_dim.luma();
            assert!(
                d > lo && d < hi,
                "dark={dark}: 次要文字 {d} 不在 {lo}..{hi} 之间"
            );
        }
    }

    #[test]
    fn light_accent_gets_dark_foreground() {
        let t = Tokens::compose(
            Desk::Gnome,
            false,
            Some(Rgba::rgb(250, 220, 40)),
            None,
            None,
            String::new(),
        );
        assert!(t.accent_text.luma() < 100, "黄底应当配深色字");
    }
}
