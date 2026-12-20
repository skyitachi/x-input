//! 候选窗外观的配置层。
//!
//! 解析顺序（后者覆盖前者）：
//!   内置默认 → /etc/xime/config.ini → $XDG_CONFIG_HOME/xime/config.ini
//!   → 环境变量 XIME_THEME → 命令行 `--theme/--popup/--popup-cols`
//!
//! 主题有两种来源：
//!   1. xime 自己的 `config.ini`（`[xime]` + `[colors]` + `[metrics]`）
//!   2. **fcitx5 的 theme.conf**（`--theme fcitx:omarchy`）。它是 KConfig/INI 格式，
//!      这里实现需要的子集：颜色、内外边距、边框宽度。纯色主题可以 100% 还原；
//!      带 `Image=` 的九宫格背景不吃（xime 没有图片解码器，见 README）。
//!
//! 不引入 ini/toml crate：格式就几十行，自己写能把二进制体积和构建时间守住，
//! 也和当初自研 keymap 解析是同一条思路。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use crate::popup::{colors, Colors, Layout, Style};
use crate::render::argb;

/// 版面度量。默认几何对齐 MSIME 候选卡片（CandidateChromeMetrics）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Metrics {
    /// 面板左右内边距
    pub pad_x: i32,
    /// 面板上下内边距
    pub pad_y: i32,
    /// 单个候选内部左右留白
    pub item_pad_x: i32,
    /// 候选之间水平间距（横排/网格）
    pub item_gap: i32,
    /// 行间距
    pub row_gap: i32,
    /// 面板圆角
    pub radius: i32,
    /// 选中块圆角
    pub hl_radius: i32,
    /// 选中块相对文字行的上下外扩
    pub hl_pad_y: i32,
    /// 面板描边宽度（0 表示不描边）
    pub border_w: i32,
    /// 正文字号（逻辑像素，10..=28）
    pub font_size: i32,
    /// 卡片底色与描边不透明度百分比（50..=100）
    pub opacity: u8,
    /// 候选窗最小宽度（0 表示不限制）
    pub min_width: i32,
    /// 是否显示首行（拼音 + 页码）
    pub show_header: bool,
    /// 首行内是否显示拼音
    pub show_preedit: bool,
    /// 首行右侧是否显示 `1 / N` 与翻页箭头
    pub show_page_number: bool,
    /// 选中项左侧是否显示 3px 竖条
    pub show_selected_bar: bool,
    /// 是否绘制柔和圆角外阴影
    pub show_shadow: bool,
    /// 序号是否带点（`1. 你好` vs `1 你好`）
    pub number_with_dot: bool,
}

impl Default for Metrics {
    fn default() -> Self {
        Metrics {
            pad_x: crate::popup::PAD_X,
            pad_y: crate::popup::PAD_Y,
            item_pad_x: crate::popup::ITEM_PAD_X,
            item_gap: crate::popup::ITEM_GAP,
            row_gap: crate::popup::ROW_GAP,
            radius: crate::popup::RADIUS,
            hl_radius: 6,
            hl_pad_y: 1,
            border_w: 1,
            font_size: 15,
            opacity: 100,
            min_width: 0,
            show_header: true,
            show_preedit: true,
            show_page_number: true,
            show_selected_bar: false,
            show_shadow: true,
            number_with_dot: false,
        }
    }
}

/// 一套完整外观：颜色 + 度量
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Theme {
    pub name: String,
    pub dark: bool,
    pub colors: Colors,
    pub metrics: Metrics,
}

impl Default for Theme {
    fn default() -> Self {
        Theme::plasma_light()
    }
}

/// KDE Plasma（Breeze）候选窗默认几何：6px 卡片圆角、4px 选中块圆角、1px 细描边。
pub fn plasma_metrics() -> Metrics {
    Metrics {
        pad_x: 5,
        pad_y: 5,
        item_pad_x: 8,
        item_gap: 2,
        row_gap: 2,
        radius: 6,
        hl_radius: 4,
        hl_pad_y: 1,
        border_w: 1,
        ..Metrics::default()
    }
}

/// Omarchy（Hyprland / Tokyo Night）候选窗默认几何：锐利直角 + 2px 边框。
pub fn omarchy_metrics() -> Metrics {
    Metrics {
        pad_x: 6,
        pad_y: 5,
        item_pad_x: 9,
        item_gap: 3,
        row_gap: 2,
        radius: 0,
        hl_radius: 0,
        hl_pad_y: 1,
        border_w: 2,
        ..Metrics::default()
    }
}

fn mix_rgb(a: (u8, u8, u8), b: (u8, u8, u8), t: f32) -> (u8, u8, u8) {
    let f = |x: u8, y: u8| {
        (x as f32 * (1.0 - t) + y as f32 * t)
            .round()
            .clamp(0.0, 255.0) as u8
    };
    (f(a.0, b.0), f(a.1, b.1), f(a.2, b.2))
}

fn unpremul_rgb(c: u32) -> (u8, u8, u8) {
    let a = (c >> 24) & 0xFF;
    if a == 0 {
        return (0, 0, 0);
    }
    let un = |v: u32| (((v * 255 + a / 2) / a).min(255)) as u8;
    (un((c >> 16) & 0xFF), un((c >> 8) & 0xFF), un(c & 0xFF))
}

fn rgb_luma(r: u8, g: u8, b: u8) -> u32 {
    (r as u32 * 299 + g as u32 * 587 + b as u32 * 114) / 1000
}

fn with_alpha_rgb(rgb: (u8, u8, u8), alpha: u8) -> u32 {
    argb(alpha, rgb.0, rgb.1, rgb.2)
}

impl Theme {
    fn with_palette(name: &str, dark: bool, colors: Colors, metrics: Metrics) -> Theme {
        Theme {
            name: name.into(),
            dark,
            colors,
            metrics,
        }
    }

    /// KDE Plasma 浅色预设（Breeze Light，纯内存、不读宿主配置）。
    pub fn plasma_light() -> Theme {
        Theme::with_palette("plasma", false, colors(false), plasma_metrics())
    }

    /// KDE Plasma 深色预设（Breeze Dark，纯内存、不读宿主配置）。
    pub fn plasma_dark() -> Theme {
        Theme::with_palette("plasma", true, colors(true), plasma_metrics())
    }

    /// 按明暗与可选自定义 Plasma 强调色组装 KDE Plasma 主题。
    pub fn plasma_with(dark: bool, custom_accent: Option<(u8, u8, u8)>) -> Theme {
        let mut c = colors(dark);
        // 仅当用户在 Plasma 系统设置中修改了非默认 Breeze 蓝（#3daee9）的强调色时才覆盖，
        // 默认 Breeze 蓝保留经过对比度微调的 Breeze Light / Dark 色槽。
        if let Some((r, g, b)) = custom_accent {
            if (r, g, b) != (61, 174, 233) {
                let acc = argb(255, r, g, b);
                let sel_fg = crate::skin::readable_selected_text(acc);
                let sel_fg_rgb = unpremul_rgb(sel_fg);
                c.accent = acc;
                c.sel_bg = acc;
                c.sel_text = sel_fg;
                c.sel_number = with_alpha_rgb(sel_fg_rgb, 214);
                c.preedit = acc;
                c.preedit_caret = acc;
                c.selected_bar = acc;
            }
        }
        Theme::with_palette("plasma", dark, c, plasma_metrics())
    }

    /// 适配 KDE Plasma（Breeze）：自动跟随系统明暗，并读取 `kdeglobals` 强调色。
    pub fn plasma() -> Theme {
        let dark = detect_system_dark();
        let accent = kdeglobals_accent();
        Theme::plasma_with(dark, accent)
    }

    /// Omarchy 默认配色（Tokyo Night，纯内存、不读宿主配置）。
    pub fn omarchy_default() -> Theme {
        let c = Colors {
            bg: argb(252, 0x1A, 0x1B, 0x26),
            border: argb(255, 0x3B, 0x42, 0x61),
            text: argb(255, 0xC0, 0xCA, 0xF5),
            number: argb(255, 0x73, 0x7A, 0xA2),
            accent: argb(255, 0x7A, 0xA2, 0xF7),
            sel_bg: argb(255, 0x7A, 0xA2, 0xF7),
            sel_text: argb(255, 0x1A, 0x1B, 0x26),
            sel_number: argb(196, 0x1A, 0x1B, 0x26),
            preedit: argb(255, 0x7A, 0xA2, 0xF7),
            preedit_caret: argb(255, 0x7D, 0xCF, 0xFF),
            selected_bar: argb(255, 0x7D, 0xCF, 0xFF),
        };
        Theme::with_palette("omarchy", true, c, omarchy_metrics())
    }

    /// 从 Omarchy `colors.toml` 核心色槽推导整套候选窗配色（用于自动同步 `omarchy-theme-set`）。
    pub fn omarchy_from_colors(
        bg: (u8, u8, u8),
        fg: (u8, u8, u8),
        accent: (u8, u8, u8),
        border: Option<(u8, u8, u8)>,
        number: Option<(u8, u8, u8)>,
    ) -> Theme {
        let dark = rgb_luma(bg.0, bg.1, bg.2) < 128;
        let border_rgb = border.unwrap_or_else(|| mix_rgb(bg, accent, 0.34));
        let number_rgb = number.unwrap_or_else(|| mix_rgb(fg, bg, 0.42));
        let accent_c = argb(255, accent.0, accent.1, accent.2);
        let sel_text_c = if dark && rgb_luma(accent.0, accent.1, accent.2) >= 120 {
            argb(255, bg.0, bg.1, bg.2)
        } else {
            crate::skin::readable_selected_text(accent_c)
        };
        let sel_text_rgb = unpremul_rgb(sel_text_c);
        let c = Colors {
            bg: argb(252, bg.0, bg.1, bg.2),
            border: argb(255, border_rgb.0, border_rgb.1, border_rgb.2),
            text: argb(255, fg.0, fg.1, fg.2),
            number: argb(255, number_rgb.0, number_rgb.1, number_rgb.2),
            accent: accent_c,
            sel_bg: accent_c,
            sel_text: sel_text_c,
            sel_number: with_alpha_rgb(sel_text_rgb, 196),
            preedit: accent_c,
            preedit_caret: accent_c,
            selected_bar: accent_c,
        };
        Theme::with_palette("omarchy", dark, c, omarchy_metrics())
    }

    /// 适配 Omarchy：存在 `~/.config/omarchy/current/theme/colors.toml` 时动态同步当前主题，
    /// 否则使用内置 Tokyo Night 配色。
    pub fn omarchy() -> Theme {
        if let Some(t) = load_omarchy_current_theme() {
            return t;
        }
        Theme::omarchy_default()
    }

    /// 按当前桌面自动选择 2 套内置主题之一：Omarchy/Hyprland 用 `omarchy`，其余用 `plasma`。
    pub fn default_for_desktop() -> Theme {
        if is_omarchy_desktop() {
            Theme::omarchy()
        } else {
            Theme::plasma()
        }
    }

    /// 兼容别名：`system` → 按桌面选 `plasma` / `omarchy`。
    pub fn system() -> Theme {
        Theme::default_for_desktop()
    }

    /// 兼容别名：`light` → KDE Plasma Breeze Light。
    pub fn light() -> Theme {
        let mut t = Theme::plasma_light();
        t.name = "light".into();
        t
    }

    /// 兼容别名：`dark` → KDE Plasma Breeze Dark。
    pub fn dark() -> Theme {
        let mut t = Theme::plasma_dark();
        t.name = "dark".into();
        t
    }

    /// 从 fcitx5 的 theme.conf 映射。字段对应关系见 README「兼容 fcitx 主题」。
    pub fn from_fcitx(ini: &Ini, name: &str) -> Theme {
        let bg = ini.color("InputPanel/Background", "Color", Theme::light().colors.bg);
        // fcitx 没有「深色主题」标记键，用背景亮度判断（BT.601 luma）
        let luma = (77 * ((bg >> 16) & 0xFF) + 150 * ((bg >> 8) & 0xFF) + 29 * (bg & 0xFF)) >> 8;
        let mut th = if luma < 128 {
            Theme::dark()
        } else {
            Theme::light()
        };

        th.name = name.to_string();
        th.dark = luma < 128;

        // 颜色：InputPanel 段的三个键 + Background 段
        th.colors.bg = bg;
        th.colors.border = ini.color("InputPanel/Background", "BorderColor", th.colors.border);
        th.colors.text = ini.color("InputPanel", "NormalColor", th.colors.text);
        // fcitx 里 HighlightCandidateColor 是选中项的文字色，不是块色；块色是 HighlightBackgroundColor
        th.colors.sel_text = ini.color("InputPanel", "HighlightCandidateColor", th.colors.sel_text);
        let accent = ini.color(
            "InputPanel",
            "HighlightBackgroundColor",
            ini.color("InputPanel/Highlight", "Color", th.colors.accent),
        );
        th.colors.accent = accent;
        // fcitx5 只有一个高亮块底色：同步到 sel_bg 与新派生槽
        th.colors.sel_bg = accent;
        th.colors.preedit = accent;
        th.colors.preedit_caret = accent;
        th.colors.selected_bar = accent;
        // fcitx5 候选序号与正文同色、选中序号与选中文字同色，保持旧观感
        th.colors.number = th.colors.text;
        th.colors.sel_number = th.colors.sel_text;

        // 度量：fcitx 的边距是分层叠加的
        //   实际内边距 = ContentMargin + Background/Margin
        //   文字留白   = TextMargin.Left/Right
        //   高亮块     = 文字行高 + Highlight/Margin.Top/Bottom
        let bgm = ini.i32("InputPanel/Background/Margin", "Left", 0);
        let bgm_t = ini.i32("InputPanel/Background/Margin", "Top", 0);
        let cm = ini.i32("InputPanel/ContentMargin", "Left", 0);
        let cm_t = ini.i32("InputPanel/ContentMargin", "Top", 0);
        let tm = ini.i32("InputPanel/TextMargin", "Left", th.metrics.item_pad_x);

        th.metrics.pad_x = cm + bgm;
        th.metrics.pad_y = cm_t + bgm_t;
        th.metrics.item_pad_x = tm;
        // Spacing 是候选间距；未定义时 fcitx 用 0，靠 TextMargin 撑开呼吸感
        let spacing = ini.i32("InputPanel", "Spacing", 0);
        th.metrics.item_gap = spacing;
        th.metrics.row_gap = spacing;
        th.metrics.hl_pad_y = ini.i32("InputPanel/Highlight/Margin", "Top", 1);
        th.metrics.border_w = ini.i32("InputPanel/Background", "BorderWidth", 1);
        // fcitx 纯色主题是直角 + 直角高亮块，忠实还原就都设 0
        th.metrics.radius = 0;
        th.metrics.hl_radius = 0;
        th
    }

    /// 从 xime 自己的配置格式映射
    pub fn from_xime(ini: &Ini, name: &str) -> Theme {
        let dark = ini
            .get("xime", "dark")
            .and_then(parse_bool_loose)
            .unwrap_or(false);
        let mut th = if dark { Theme::dark() } else { Theme::light() };
        th.name = name.to_string();
        th.colors = apply_colors_ini(ini, th.colors);
        apply_metrics_ini(ini, &mut th.metrics);
        th
    }
}

/// 一份 INI 配置。段名大小写不敏感，键名精确匹配（fcitx 用驼峰键名）。
pub struct Ini {
    /// section（已转小写） → key → value
    map: HashMap<String, HashMap<String, String>>,
}

impl Ini {
    pub fn parse(text: &str) -> Ini {
        let mut map: HashMap<String, HashMap<String, String>> = HashMap::new();
        let mut section = String::new();
        for raw in text.lines() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
                continue;
            }
            if let Some(rest) = line.strip_prefix('[') {
                if let Some(end) = rest.find(']') {
                    section = rest[..end].trim().to_ascii_lowercase();
                }
                continue;
            }
            if let Some((k, v)) = line.split_once('=') {
                let k = k.trim();
                let mut v = v.trim();
                // 去掉行尾注释（fcitx 的配置文件里偶见 `Key=1 # 说明`）
                if let Some(p) = v.find(" #") {
                    v = v[..p].trim();
                }
                // 去掉成对引号
                if v.len() >= 2 && v.starts_with('"') && v.ends_with('"') {
                    v = &v[1..v.len() - 1];
                }
                map.entry(section.clone())
                    .or_default()
                    .insert(k.to_string(), v.to_string());
            }
        }
        Ini { map }
    }

    pub fn load(path: &Path) -> Option<Ini> {
        std::fs::read_to_string(path).ok().map(|s| Ini::parse(&s))
    }

    pub fn get(&self, section: &str, key: &str) -> Option<&str> {
        self.map
            .get(&section.to_ascii_lowercase())?
            .get(key)
            .map(|s| s.as_str())
    }

    pub fn i32(&self, section: &str, key: &str, default: i32) -> i32 {
        self.get(section, key)
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(default)
    }

    pub fn color(&self, section: &str, key: &str, default: u32) -> u32 {
        self.get(section, key)
            .and_then(parse_color)
            .unwrap_or(default)
    }

    /// 有 `[InputPanel]` 段就是 fcitx 主题
    pub fn is_fcitx(&self) -> bool {
        self.map.contains_key("inputpanel")
    }
}

/// 解析 `#RGB` / `#RRGGBB` / `#AARRGGBB`（fcitx 与 Qt 的约定，alpha 在前）
pub fn parse_color(s: &str) -> Option<u32> {
    let h = s.trim().strip_prefix('#').unwrap_or(s.trim());
    if !h.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let n = |i: usize| u32::from_str_radix(&h[i..i + 1], 16).ok();
    let b = |i: usize| u32::from_str_radix(&h[i..i + 2], 16).ok();
    match h.len() {
        3 => Some(crate::render::argb(
            255,
            (n(0)? * 17) as u8,
            (n(1)? * 17) as u8,
            (n(2)? * 17) as u8,
        )),
        6 => Some(crate::render::argb(
            255,
            b(0)? as u8,
            b(2)? as u8,
            b(4)? as u8,
        )),
        8 => Some(crate::render::argb(
            b(0)? as u8,
            b(2)? as u8,
            b(4)? as u8,
            b(6)? as u8,
        )),
        _ => None,
    }
}

fn parse_bool_loose(v: &str) -> Option<bool> {
    match v.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" | "on" => Some(true),
        "false" | "0" | "no" | "off" => Some(false),
        _ => None,
    }
}

/// 兼容别名：同一色槽允许多个配置键名（例如 selected_bg / sel_bg）。
fn color_with_alias(ini: &Ini, keys: &[&str]) -> Option<u32> {
    for k in keys {
        if let Some(c) = ini.get("colors", k).and_then(parse_color) {
            return Some(c);
        }
    }
    None
}

/// 把 `[colors]` 段叠加到基准配色上。
///
/// 向后兼容旧配置：旧版只有 `accent`（高亮块色）与 `selected_text`；
/// 若只写了 `accent` 没写 `selected_bg`，选中底与派生强调槽跟随 `accent`，
/// 且默认选中文字保持白色以保证可读性。
fn apply_colors_ini(ini: &Ini, base: Colors) -> Colors {
    let mut c = base;
    if let Some(v) = color_with_alias(ini, &["bg"]) {
        c.bg = v;
    }
    if let Some(v) = color_with_alias(ini, &["border"]) {
        c.border = v;
    }
    if let Some(v) = color_with_alias(ini, &["text"]) {
        c.text = v;
    }
    if let Some(v) = color_with_alias(ini, &["number"]) {
        c.number = v;
    }
    let accent_set = if let Some(v) = color_with_alias(ini, &["accent"]) {
        c.accent = v;
        true
    } else {
        false
    };
    if accent_set {
        if color_with_alias(ini, &["preedit"]).is_none() {
            c.preedit = c.accent;
        }
        if color_with_alias(ini, &["preedit_caret"]).is_none() {
            c.preedit_caret = c.accent;
        }
        if color_with_alias(ini, &["selected_bar", "sel_bar"]).is_none() {
            c.selected_bar = c.accent;
        }
    }
    let sel_bg = color_with_alias(ini, &["selected_bg", "sel_bg"]);
    let sel_text = color_with_alias(ini, &["selected_text", "sel_text"]);
    let sel_number = color_with_alias(ini, &["selected_number", "sel_number"]);
    match sel_bg {
        Some(v) => c.sel_bg = v,
        None if accent_set => {
            c.sel_bg = c.accent;
            if sel_text.is_none() {
                c.sel_text = argb(255, 255, 255, 255);
                if sel_number.is_none() {
                    c.sel_number = c.sel_text;
                }
            }
        }
        None => {}
    }
    if let Some(v) = sel_text {
        c.sel_text = v;
    }
    if let Some(v) = sel_number {
        c.sel_number = v;
    } else if sel_text.is_some() {
        // 旧配置的 selected_text 同时用于序号
        c.sel_number = c.sel_text;
    }
    if let Some(v) = color_with_alias(ini, &["preedit"]) {
        c.preedit = v;
    }
    if let Some(v) = color_with_alias(ini, &["preedit_caret"]) {
        c.preedit_caret = v;
    }
    if let Some(v) = color_with_alias(ini, &["selected_bar", "sel_bar"]) {
        c.selected_bar = v;
    }
    c
}

/// 开关键既可写在 `[xime]`，也兼容写到 `[metrics]`。
fn bool_key(ini: &Ini, key: &str, default: bool) -> bool {
    ini.get("xime", key)
        .or_else(|| ini.get("metrics", key))
        .and_then(parse_bool_loose)
        .unwrap_or(default)
}

/// 把 `[metrics]` 与 `[xime]` 的外观开关叠加到现有度量上（缺失键保留原值）。
fn apply_metrics_ini(ini: &Ini, m: &mut Metrics) {
    let d = *m;
    m.pad_x = ini.i32("metrics", "pad_x", d.pad_x);
    m.pad_y = ini.i32("metrics", "pad_y", d.pad_y);
    m.item_pad_x = ini.i32("metrics", "item_pad_x", d.item_pad_x);
    m.item_gap = ini.i32("metrics", "item_gap", d.item_gap);
    m.row_gap = ini.i32("metrics", "row_gap", d.row_gap);
    m.radius = ini.i32("metrics", "radius", d.radius);
    m.hl_radius = ini.i32("metrics", "hl_radius", d.hl_radius);
    m.hl_pad_y = ini.i32("metrics", "hl_pad_y", d.hl_pad_y);
    m.border_w = ini.i32("metrics", "border_width", d.border_w);
    // 字号优先读 [xime]（设置页写回的位置），兼容旧配置写在 [metrics]。
    m.font_size = ini
        .i32(
            "xime",
            "font_size",
            ini.i32("metrics", "font_size", d.font_size),
        )
        .clamp(10, 28);
    m.opacity = ini
        .i32("metrics", "opacity", d.opacity as i32)
        .clamp(50, 100) as u8;
    m.min_width = ini.i32("metrics", "min_width", d.min_width).clamp(0, 640);
    m.show_header = bool_key(ini, "show_header", d.show_header);
    m.show_preedit = bool_key(ini, "show_preedit", d.show_preedit);
    m.show_page_number = bool_key(ini, "show_page_number", d.show_page_number);
    m.show_selected_bar = bool_key(ini, "show_selected_bar", d.show_selected_bar);
    m.show_shadow = bool_key(ini, "show_shadow", d.show_shadow);
    m.number_with_dot = bool_key(ini, "number_with_dot", d.number_with_dot);
}

// ---------------------------------------------------------------- 系统明暗探测

fn parse_dark_override(v: &str) -> Option<bool> {
    match v.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "dark" | "yes" | "on" => Some(true),
        "0" | "false" | "light" | "no" | "off" => Some(false),
        _ => None,
    }
}

fn parse_gsettings_color_scheme(s: &str) -> Option<bool> {
    let t = s
        .trim()
        .trim_matches('\'')
        .trim_matches('"')
        .trim()
        .to_ascii_lowercase();
    if t.is_empty() {
        return None;
    }
    Some(t.contains("dark"))
}

fn gsettings_dark() -> Option<bool> {
    let out = std::process::Command::new("gsettings")
        .args(["get", "org.gnome.desktop.interface", "color-scheme"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    parse_gsettings_color_scheme(&String::from_utf8_lossy(&out.stdout))
}

fn parse_kdeglobals_dark(text: &str) -> Option<bool> {
    let mut cur = String::new();
    let mut bg = None;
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
        if cur == "colors:window" && k.trim() == "BackgroundNormal" {
            let parts: Vec<u32> = v
                .split(',')
                .filter_map(|p| p.trim().parse::<u32>().ok())
                .collect();
            let (r, g, b) = if parts.len() == 3 {
                (parts[0], parts[1], parts[2])
            } else if parts.len() == 4 {
                (parts[1], parts[2], parts[3])
            } else {
                continue;
            };
            let luma = (r * 299 + g * 587 + b * 114) / 1000;
            bg = Some(luma < 128);
        }
    }
    bg
}

fn config_home() -> Option<PathBuf> {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
}

fn parse_kdeglobals_accent(text: &str) -> Option<(u8, u8, u8)> {
    let mut cur = String::new();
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
        if cur == "colors:selection" && k.trim() == "BackgroundNormal" {
            let parts: Vec<u8> = v
                .split(',')
                .filter_map(|p| p.trim().parse::<u8>().ok())
                .collect();
            if parts.len() == 3 {
                return Some((parts[0], parts[1], parts[2]));
            } else if parts.len() == 4 {
                return Some((parts[1], parts[2], parts[3]));
            }
        }
    }
    None
}

fn kdeglobals_accent() -> Option<(u8, u8, u8)> {
    let text = std::fs::read_to_string(config_home()?.join("kdeglobals")).ok()?;
    parse_kdeglobals_accent(&text)
}

fn parse_omarchy_colors_toml(text: &str) -> Option<Theme> {
    let mut bg = None;
    let mut fg = None;
    let mut accent = None;
    let mut border = None;
    let mut muted = None;
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with('[') {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let key = k.trim();
        // 去掉行尾注释与成对引号
        let mut val = v.trim();
        if let Some(rest) = val.strip_prefix('"') {
            if let Some(end) = rest.find('"') {
                val = &rest[..end];
            }
        } else if let Some(rest) = val.strip_prefix('\'') {
            if let Some(end) = rest.find('\'') {
                val = &rest[..end];
            }
        } else if let Some(p) = val.find('#') {
            if p > 0 {
                val = val[..p].trim();
            }
        }
        let Some(c) = parse_color(val) else {
            continue;
        };
        let rgb = unpremul_rgb(c);
        match key {
            "background" | "bg" => bg = Some(rgb),
            "foreground" | "fg" => fg = Some(rgb),
            "accent" => accent = Some(rgb),
            "border" | "selection_background" | "selection" => {
                if border.is_none() || key == "border" {
                    border = Some(rgb);
                }
            }
            "color8" => muted = Some(rgb),
            _ => {}
        }
    }
    let (bg, fg, accent) = (bg?, fg?, accent?);
    Some(Theme::omarchy_from_colors(bg, fg, accent, border, muted))
}

fn load_omarchy_current_theme() -> Option<Theme> {
    let path = config_home()?.join("omarchy/current/theme/colors.toml");
    let text = std::fs::read_to_string(path).ok()?;
    parse_omarchy_colors_toml(&text)
}

fn is_kde_desktop() -> bool {
    [
        "XDG_CURRENT_DESKTOP",
        "XDG_SESSION_DESKTOP",
        "DESKTOP_SESSION",
    ]
    .iter()
    .filter_map(|k| std::env::var(k).ok())
    .any(|v| {
        let lc = v.to_ascii_lowercase();
        lc.contains("kde") || lc.contains("plasma")
    })
}

fn is_omarchy_desktop() -> bool {
    if let Some(cfg) = config_home() {
        if cfg.join("omarchy").is_dir() {
            return true;
        }
    }
    [
        "XDG_CURRENT_DESKTOP",
        "XDG_SESSION_DESKTOP",
        "DESKTOP_SESSION",
    ]
    .iter()
    .filter_map(|k| std::env::var(k).ok())
    .any(|v| v.to_ascii_lowercase().contains("hyprland"))
}

fn kdeglobals_dark() -> Option<bool> {
    let text = std::fs::read_to_string(config_home()?.join("kdeglobals")).ok()?;
    parse_kdeglobals_dark(&text)
}

fn parse_gtk_settings_dark(text: &str) -> Option<bool> {
    let mut theme = None;
    let mut prefer = None;
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        match k.trim() {
            "gtk-theme-name" => {
                theme = Some(
                    v.trim()
                        .trim_matches('"')
                        .trim_matches('\'')
                        .to_ascii_lowercase(),
                )
            }
            "gtk-application-prefer-dark-theme" => prefer = parse_bool_loose(v.trim()),
            _ => {}
        }
    }
    if let Some(p) = prefer {
        return Some(p);
    }
    theme.map(|t| t.contains("dark"))
}

fn gtk_settings_dark() -> Option<bool> {
    let base = config_home()?;
    for rel in ["gtk-4.0/settings.ini", "gtk-3.0/settings.ini"] {
        if let Ok(text) = std::fs::read_to_string(base.join(rel)) {
            if let Some(d) = parse_gtk_settings_dark(&text) {
                return Some(d);
            }
        }
    }
    None
}

fn resolve_dark_choice<G, K, T>(override_value: Option<&str>, gnome: G, kde: K, gtk: T) -> bool
where
    G: FnOnce() -> Option<bool>,
    K: FnOnce() -> Option<bool>,
    T: FnOnce() -> Option<bool>,
{
    if let Some(v) = override_value {
        if let Some(b) = parse_dark_override(v) {
            return b;
        }
    }
    if let Some(b) = gnome() {
        return b;
    }
    if let Some(b) = kde() {
        return b;
    }
    if let Some(b) = gtk() {
        return b;
    }
    false
}

/// 探测桌面当前是否使用深色模式。
///
/// 优先级：`XIME_DARK`（`1/true/dark` 或 `0/false/light`）→ 当前桌面原生配置
/// （KDE 下 `kdeglobals` 优先于 `gsettings`；其余桌面 `gsettings` 优先）→ GTK `settings.ini` → false。
pub fn detect_system_dark() -> bool {
    let override_value = std::env::var("XIME_DARK").ok();
    if is_kde_desktop() {
        resolve_dark_choice(
            override_value.as_deref(),
            kdeglobals_dark,
            gsettings_dark,
            gtk_settings_dark,
        )
    } else {
        resolve_dark_choice(
            override_value.as_deref(),
            gsettings_dark,
            kdeglobals_dark,
            gtk_settings_dark,
        )
    }
}

/// fcitx 主题目录（用户优先）
fn fcitx_dirs() -> Vec<PathBuf> {
    let mut v = Vec::new();
    if let Some(h) = std::env::var_os("XDG_DATA_HOME") {
        v.push(PathBuf::from(h).join("fcitx5/themes"));
    } else if let Some(h) = std::env::var_os("HOME") {
        v.push(PathBuf::from(h).join(".local/share/fcitx5/themes"));
    }
    v.push(PathBuf::from("/usr/share/fcitx5/themes"));
    v
}

/// 用户配置目录（`$XDG_CONFIG_HOME/xime`）。设置页保存时只写这里，
/// 绝不碰 `/etc/xime`——那是发行版打包的位置，普通用户也没有写权限。
pub fn config_dir() -> Option<PathBuf> {
    if let Some(h) = std::env::var_os("XDG_CONFIG_HOME") {
        return Some(PathBuf::from(h).join("xime"));
    }
    std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config/xime"))
}

/// 按名字找 fcitx 主题的 theme.conf
pub fn find_fcitx(name: &str) -> Option<PathBuf> {
    for dir in fcitx_dirs() {
        let p = dir.join(name).join("theme.conf");
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

/// 列出所有能找到的 fcitx5 主题（用户目录优先，同名去重）
pub fn list_fcitx() -> Vec<(String, PathBuf)> {
    let mut out: Vec<(String, PathBuf)> = Vec::new();
    for dir in fcitx_dirs() {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut items: Vec<_> = rd.filter_map(|e| e.ok()).collect();
        items.sort_by_key(|e| e.file_name());
        for e in items {
            let conf = e.path().join("theme.conf");
            if !conf.is_file() {
                continue;
            }
            let name = e.file_name().to_string_lossy().to_string();
            if !out.iter().any(|(n, _)| *n == name) {
                out.push((name, conf));
            }
        }
    }
    out
}

/// 把内部预乘颜色还原成 `#RRGGBB` / `#AARRGGBB`（打印用）
pub fn to_hex(c: u32) -> String {
    let a = (c >> 24) & 0xFF;
    let un = |v: u32| (v * 255).checked_div(a).unwrap_or(0).min(255);
    let (r, g, b) = (un((c >> 16) & 0xFF), un((c >> 8) & 0xFF), un(c & 0xFF));
    if a == 255 {
        format!("#{r:02x}{g:02x}{b:02x}")
    } else {
        format!("#{a:02x}{r:02x}{g:02x}{b:02x}")
    }
}

/// 按名字/路径解析主题。返回 None 表示这个名字不认识。
pub fn resolve_theme(spec: &str) -> Option<Theme> {
    match spec.trim().to_ascii_lowercase().as_str() {
        "plasma" | "kde" | "kde-plasma" | "breeze" => return Some(Theme::plasma()),
        "omarchy" => return Some(Theme::omarchy()),
        // 兼容旧配置短名
        "system" => return Some(Theme::system()),
        "light" => return Some(Theme::light()),
        "dark" => return Some(Theme::dark()),
        _ => {}
    }
    if let Some(id) = spec.strip_prefix("skin:") {
        let manifest = crate::skin::load_skin_by_id(id)?;
        return Some(manifest.to_theme(detect_system_dark()));
    }
    if let Some(name) = spec.strip_prefix("fcitx:") {
        let p = find_fcitx(name)?;
        let ini = Ini::load(&p)?;
        return Some(Theme::from_fcitx(&ini, name));
    }
    // 直接指向皮肤文件（通常是 skin.toml）
    if spec.ends_with(".toml") {
        let manifest = crate::skin::load_skin_file(Path::new(spec))?;
        return Some(manifest.to_theme(detect_system_dark()));
    }
    // 当成文件路径
    if spec.contains('/') || spec.ends_with(".conf") || spec.ends_with(".ini") {
        let p = Path::new(spec);
        let ini = Ini::load(p)?;
        // fcitx 主题的文件名一律叫 theme.conf，名字得取所在目录
        let name = if ini.is_fcitx() {
            p.parent()
                .and_then(|d| d.file_name())
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| "theme".into())
        } else {
            p.file_stem()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_default()
        };
        return Some(if ini.is_fcitx() {
            Theme::from_fcitx(&ini, &name)
        } else {
            Theme::from_xime(&ini, &name)
        });
    }
    // 当成名字：先找 xime 主题目录，再找皮肤包目录，最后找 fcitx
    if let Some(dir) = config_dir() {
        for ext in ["ini", "conf"] {
            let p = dir.join("themes").join(format!("{spec}.{ext}"));
            if let Ok(text) = std::fs::read_to_string(&p) {
                let ini = Ini::parse(&text);
                return Some(if ini.is_fcitx() {
                    Theme::from_fcitx(&ini, spec)
                } else {
                    Theme::from_xime(&ini, spec)
                });
            }
        }
    }
    if let Some(manifest) = crate::skin::load_skin_by_id(spec) {
        return Some(manifest.to_theme(detect_system_dark()));
    }
    if let Some(p) = find_fcitx(spec) {
        let ini = Ini::load(&p)?;
        return Some(Theme::from_fcitx(&ini, spec));
    }
    None
}

/// 自绘候选窗用哪个后端（只影响 DBus 前端；Wayland 前端走 input_popup_surface）
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PopupBackend {
    /// 自动：Wayland 会话先用 layer-shell overlay（能压住启动器），
    /// 不可用退 X11 override-redirect 窗口，再不行交回客户端自绘
    Auto,
    /// 只用 layer-shell；合成器不支持（GNOME）就交回客户端
    Layer,
    /// 只用 X11 override-redirect 窗口
    X11,
    /// 完全不画，发 `UpdateClientSideUI` 让客户端自绘
    Client,
}

impl PopupBackend {
    /// 从配置里的字符串还原。设置页写回的是 `label()` 的那个词，
    /// 所以这里必须跟 `label()` 一一对应。
    pub fn parse(s: &str) -> Option<PopupBackend> {
        match s.trim().to_ascii_lowercase().as_str() {
            "auto" | "" | "self" | "1" | "true" | "yes" | "on" => Some(PopupBackend::Auto),
            "layer" | "layer-shell" | "wayland" => Some(PopupBackend::Layer),
            "x11" | "xcb" => Some(PopupBackend::X11),
            "client" | "none" | "0" | "false" | "no" | "off" => Some(PopupBackend::Client),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            PopupBackend::Auto => "auto",
            PopupBackend::Layer => "layer",
            PopupBackend::X11 => "x11",
            PopupBackend::Client => "client",
        }
    }
}

/// 一条「按应用设默认输入法」的规则。
///
/// `pattern` 已转小写；以 `*` 结尾时表示前缀匹配（`code*` 命中 code / code-insiders）。
/// `chinese` 为目标状态：true=中文，false=英文。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppRule {
    pub pattern: String,
    pub chinese: bool,
}

impl AppRule {
    /// 判断这条规则是否命中某个程序名。程序名先转小写并只取 basename。
    pub fn matches(&self, program_lc: &str) -> bool {
        if let Some(prefix) = self.pattern.strip_suffix('*') {
            program_lc.starts_with(prefix)
        } else {
            self.pattern == program_lc
        }
    }

    /// 规则的具体度，越大越优先。精确名永远压过通配；同为通配时前缀更长的更具体。
    ///
    /// 有了它，`code-insiders=zh` 和 `code*=en` 同时存在时，`code-insiders`
    /// 一定取中文——与两条规则在配置里的先后无关。
    fn specificity(&self) -> (bool, usize) {
        match self.pattern.strip_suffix('*') {
            Some(prefix) => (false, prefix.len()),
            None => (true, self.pattern.len()),
        }
    }
}

/// 在一组规则里按程序名求默认中英状态。程序名取 basename、转小写；
/// 命中多条时取**最具体**的那条（精确名 > 长前缀 > 短前缀）。
///
/// 这里刻意不按出现顺序取首条：`[apps]` 的键是按散列表存的，迭代顺序不稳定，
/// 靠顺序决定优先级会让重叠规则的结果随机。
pub fn match_app(apps: &[AppRule], program: &str) -> Option<bool> {
    // 归一化统一走 app_name::normalize：四种来源（fcitx5 program / KWin 推送 /
    // Hyprland class / X11 WM_CLASS）给的形态不一样，规则匹配前必须先拉平，
    // 否则同一应用在不同桌面上要写不同规则。
    let lc = crate::app_mode::normalize(program);
    if lc.is_empty() {
        return None;
    }
    apps.iter()
        .filter(|r| r.matches(&lc))
        .max_by_key(|r| r.specificity())
        .map(|r| r.chinese)
}

/// 最终生效的设置
///
/// `PartialEq` 是给设置页做脏判定的：保存前拿当前值跟基线比一次，
/// 没变就不写盘，免得只点了一下开关又关回去也去备份一次配置。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    pub layout: Layout,
    pub cols: usize,
    pub theme: Theme,
    /// 候选窗由谁画、用哪个后端
    pub popup_backend: PopupBackend,
    /// 按应用设默认输入法的规则（`[apps]` 段），解析后按程序名排序
    pub apps: Vec<AppRule>,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            layout: Layout::Horizontal,
            cols: 3,
            theme: Theme::default_for_desktop(),
            popup_backend: PopupBackend::Auto,
            apps: Vec::new(),
        }
    }
}

impl Settings {
    /// 叠一份配置文件
    pub fn apply(&mut self, ini: &Ini, base: &Path) {
        if let Some(v) = ini.get("xime", "layout") {
            if let Some(l) = Layout::parse(v) {
                self.layout = l;
            }
        }
        if let Some(v) = ini.get("xime", "cols") {
            if let Ok(n) = v.parse::<usize>() {
                if (1..=9).contains(&n) {
                    self.cols = n;
                }
            }
        }
        if let Some(v) = ini.get("xime", "theme") {
            // 相对名按配置文件所在目录找，便于把主题和配置放在一起
            let cand = if v.contains('/') {
                PathBuf::from(v)
            } else {
                base.join(v)
            };
            if let Some(t) = resolve_theme(cand.to_str().unwrap_or(v)) {
                self.theme = t;
            } else if let Some(t) = resolve_theme(v) {
                self.theme = t;
            }
        }
        // 按应用设默认输入法：[apps] 段的 key 是程序名（可尾通配），value 是 zh/en
        if let Some(sec) = ini.map.get("apps") {
            for (prog, val) in sec {
                let chinese = match val.trim().to_ascii_lowercase().as_str() {
                    "zh" | "chinese" | "cn" | "1" | "true" | "yes" => true,
                    "en" | "english" | "0" | "false" | "no" => false,
                    other => {
                        eprintln!("xime: [apps] {prog}={other} 无法识别，可选 zh/en");
                        continue;
                    }
                };
                self.apps.push(AppRule {
                    // 规则键也走别名收敛：用户写 `wpsoffice = zh` 与写
                    // `wps = zh` 等价，两条都命中 KWin 推来的 wpsoffice。
                    pattern: crate::app_mode::canonical_pattern(prog),
                    chinese,
                });
            }
            // 键来自散列表，顺序不稳定；排一下让 `--app-modes` 输出可读且可 diff。
            // 匹配优先级由 AppRule::specificity 决定，与此顺序无关。
            self.apps.sort_by(|a, b| a.pattern.cmp(&b.pattern));
        }
        // 配置文件里直接写颜色/度量也是合法的（覆盖当前主题）
        if ini.map.contains_key("colors") {
            // 只覆盖写了的键，其余沿用当前主题
            self.theme.colors = apply_colors_ini(ini, self.theme.colors);
        }
        // 候选窗后端：auto / layer / x11 / client
        if let Some(v) = ini.get("xime", "popup_backend") {
            match PopupBackend::parse(v) {
                Some(b) => self.popup_backend = b,
                None => {
                    eprintln!("xime: popup_backend={v} 无法识别，可选 auto/layer/x11/client")
                }
            }
        } else if let Some(v) = ini.get("xime", "x11_popup") {
            // 旧键保留：self → auto（现在优先 layer-shell），client → client
            match PopupBackend::parse(v) {
                Some(b) => self.popup_backend = b,
                None => eprintln!("xime: x11_popup={v} 无法识别，可选 self/client"),
            }
        }
        // 外观开关既可在 [xime] 也可在 [metrics]，缺省保留当前主题值
        apply_metrics_ini(ini, &mut self.theme.metrics);
    }

    /// 按程序名查 `[apps]` 规则。程序名取 basename、转小写后再匹配；
    /// 命中多条时取最先出现的那条（配置文件靠后叠加，且后写的分段覆盖前面的）。
    pub fn app_default(&self, program: &str) -> Option<bool> {
        match_app(&self.apps, program)
    }

    /// 读全局配置：系统 → 用户 → 环境变量
    pub fn load() -> Settings {
        let mut s = Settings::default();

        if let Some(ini) = Ini::load(Path::new("/etc/xime/config.ini")) {
            s.apply(&ini, Path::new("/etc/xime"));
        }
        if let Some(dir) = config_dir() {
            if let Some(ini) = Ini::load(&dir.join("config.ini")) {
                s.apply(&ini, &dir);
            }
        }
        if let Ok(v) = std::env::var("XIME_THEME") {
            match resolve_theme(&v) {
                Some(t) => s.theme = t,
                None => eprintln!("xime: XIME_THEME={v} 找不到对应主题，沿用默认"),
            }
        }
        // 临时开关：改配置要重装/重登，调试观感时用环境变量更省事
        if let Ok(v) = std::env::var("XIME_POPUP_BACKEND") {
            match PopupBackend::parse(&v) {
                Some(b) => s.popup_backend = b,
                None => eprintln!("xime: XIME_POPUP_BACKEND={v} 无法识别"),
            }
        } else if let Ok(v) = std::env::var("XIME_X11_POPUP") {
            s.popup_backend = PopupBackend::parse(&v).unwrap_or(PopupBackend::Auto);
        }
        s
    }
}

/// 会被热重载监视的配置文件
pub fn watched_paths() -> Vec<PathBuf> {
    let mut v = vec![PathBuf::from("/etc/xime/config.ini")];
    if let Some(dir) = config_dir() {
        v.push(dir.join("config.ini"));
    }
    v
}

/// 配置文件指纹：mtime（秒 + 纳秒）、文件大小、inode；缺失文件用固定哨兵。
///
/// 旧实现只混入 mtime 秒 + len：同秒内的**等长改写**（`konsole = zh` →
/// `konsole = en`、`cols = 3` → `cols = 4`）会得到相同指纹，热重载静默漏检。
/// `settings/model.rs` 保存配置时是「临时文件 + rename」原子替换，inode 必变，
/// 再把纳秒时间戳纳入即可彻底消灭盲区。
pub fn stamp_paths(paths: &[PathBuf]) -> u64 {
    const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;
    let mut h = FNV_OFFSET;
    let mut mix = |v: u64| {
        h ^= v;
        h = h.wrapping_mul(FNV_PRIME);
    };

    mix(paths.len() as u64);
    for p in paths {
        match std::fs::metadata(p) {
            Ok(md) => {
                mix(1);
                let (secs, nanos) = md
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| (d.as_secs(), d.subsec_nanos() as u64))
                    .unwrap_or((0, 0));
                mix(secs);
                mix(nanos);
                mix(md.len());
                #[cfg(unix)]
                {
                    use std::os::unix::fs::MetadataExt;
                    mix(md.ino());
                }
            }
            Err(_) => {
                // 缺失必须与「存在但为空」区分开，否则删掉配置不会触发重载。
                mix(0x9e37_79b9_7f4a_7c15);
                mix(0);
            }
        }
    }
    h
}

/// 配置文件指纹。不变就说明没改过。
pub fn stamp() -> u64 {
    stamp_paths(&watched_paths())
}

// ---------------------------------------------------------------- 共享运行时配置

/// 命令行的样式覆盖。优先级高于磁盘配置，且**必须跨越热重载继续生效**。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CliOverrides {
    pub layout: Option<Layout>,
    pub cols: Option<usize>,
    pub theme: Option<Theme>,
}

/// 一次配置重载后的只读快照。
#[derive(Clone, Debug)]
pub struct ConfigSnapshot {
    pub settings: Settings,
    /// 已叠加 CLI 覆盖的最终样式，渲染路径直接 clone 使用。
    pub style: Style,
    pub generation: u64,
    pub apps_generation: u64,
}

struct ReloadGate {
    checked_at: Option<Instant>,
    stamp: u64,
}

type Loader = Box<dyn Fn() -> Settings + Send + Sync>;
type Stamper = Box<dyn Fn() -> u64 + Send + Sync>;

/// 进程级共享配置存储。
///
/// - 读路径：`generation()` / `apps_generation()` 是无锁 `AtomicU64`；`style()` /
///   `app_default()` 只拿极短的读锁做纯内存操作。
/// - 重载路径：`maybe_reload()` 先做 400ms 节流，再在**锁外** `stat` 与读盘，
///   最后只拿写锁替换内存快照。
/// - Wayland、DBus、popup 线程共用同一个 `Arc<ConfigStore>`，因此一次保存全前端可见。
pub struct ConfigStore {
    gate: Mutex<ReloadGate>,
    reload_io: Mutex<()>,
    generation: AtomicU64,
    apps_generation: AtomicU64,
    inner: RwLock<ConfigSnapshot>,
    overrides: CliOverrides,
    loader: Loader,
    stamper: Stamper,
}

impl ConfigStore {
    /// 真实启动入口：从磁盘加载初始配置并记录指纹。
    pub fn load(overrides: CliOverrides) -> Arc<ConfigStore> {
        let settings = Settings::load();
        Self::build(
            settings,
            overrides,
            Box::new(Settings::load),
            Box::new(stamp),
        )
    }

    /// 测试入口：不读宿主配置文件。`replace_for_test()` 可继续驱动内存变更。
    pub fn from_settings(settings: Settings, overrides: CliOverrides) -> Arc<ConfigStore> {
        let snapshot = settings.clone();
        Self::build(
            settings,
            overrides,
            Box::new(move || snapshot.clone()),
            Box::new(|| 0),
        )
    }

    /// 测试入口：自定义读盘/指纹闭包，用于模拟等长改写、节流与失败恢复。
    pub fn with_loader(
        loader: Loader,
        stamper: Stamper,
        overrides: CliOverrides,
    ) -> Arc<ConfigStore> {
        let settings = loader();
        Self::build(settings, overrides, loader, stamper)
    }

    fn build(
        settings: Settings,
        overrides: CliOverrides,
        loader: Loader,
        stamper: Stamper,
    ) -> Arc<ConfigStore> {
        let style = style_from(&settings, &overrides);
        let stamp = stamper();
        Arc::new(ConfigStore {
            gate: Mutex::new(ReloadGate {
                checked_at: None,
                stamp,
            }),
            reload_io: Mutex::new(()),
            generation: AtomicU64::new(1),
            apps_generation: AtomicU64::new(1),
            inner: RwLock::new(ConfigSnapshot {
                settings,
                style,
                generation: 1,
                apps_generation: 1,
            }),
            overrides,
            loader,
            stamper,
        })
    }

    fn read_snapshot(&self) -> std::sync::RwLockReadGuard<'_, ConfigSnapshot> {
        self.inner.read().unwrap_or_else(|e| e.into_inner())
    }

    fn write_snapshot(&self) -> std::sync::RwLockWriteGuard<'_, ConfigSnapshot> {
        self.inner.write().unwrap_or_else(|e| e.into_inner())
    }

    /// 节流检查 + 指纹变化才重载。返回是否真的更新了内存快照。
    pub fn maybe_reload(&self) -> bool {
        let prev_stamp = {
            let mut gate = self.gate.lock().unwrap_or_else(|e| e.into_inner());
            let now = Instant::now();
            if let Some(last) = gate.checked_at {
                if now.duration_since(last) < Duration::from_millis(400) {
                    return false;
                }
            }
            gate.checked_at = Some(now);
            gate.stamp
        };

        let new_stamp = (self.stamper)();
        if new_stamp == prev_stamp {
            return false;
        }
        self.reload_inner(Some(new_stamp))
    }

    /// 跳过节流与指纹短路，立即从磁盘重载（供 `Controller1::ReloadConfig`）。
    pub fn force_reload(&self) -> bool {
        let stamp = (self.stamper)();
        self.reload_inner(Some(stamp))
    }

    /// 测试入口：直接替换内存配置，模拟一次成功的重载。
    pub fn replace_for_test(&self, settings: Settings) -> bool {
        self.apply(settings, None)
    }

    fn reload_inner(&self, stamp: Option<u64>) -> bool {
        // 串行化磁盘读：多线程同时发现变化时只读一次。
        let _io = self.reload_io.lock().unwrap_or_else(|e| e.into_inner());
        let settings = (self.loader)();
        self.apply(settings, stamp)
    }

    fn apply(&self, new_settings: Settings, stamp: Option<u64>) -> bool {
        let new_style = style_from(&new_settings, &self.overrides);
        let (changed, backend_changed, generation) = {
            let mut snap = self.write_snapshot();
            let apps_changed = snap.settings.apps != new_settings.apps;
            let backend_changed = snap.settings.popup_backend != new_settings.popup_backend;
            let changed = snap.settings != new_settings || snap.style != new_style;
            if changed {
                let generation = snap.generation + 1;
                let apps_generation = snap.apps_generation + u64::from(apps_changed);
                *snap = ConfigSnapshot {
                    settings: new_settings,
                    style: new_style,
                    generation,
                    apps_generation,
                };
                self.generation.store(generation, Ordering::Release);
                if apps_changed {
                    self.apps_generation
                        .store(apps_generation, Ordering::Release);
                }
                (true, backend_changed, generation)
            } else {
                (false, false, snap.generation)
            }
        };

        // 指纹更新放在写锁外；force/replace 路径也刷新一次，避免下一次
        // maybe_reload 立刻重复读盘。
        let stamp = stamp.unwrap_or_else(|| (self.stamper)());
        if let Ok(mut gate) = self.gate.lock() {
            gate.stamp = stamp;
        }

        if changed {
            eprintln!("xime: 配置已重载（generation {generation}）");
            if backend_changed {
                eprintln!("xime: popup_backend 已变更，需重启输入法后生效");
            }
        }
        changed
    }

    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    pub fn apps_generation(&self) -> u64 {
        self.apps_generation.load(Ordering::Acquire)
    }

    pub fn style(&self) -> Style {
        self.read_snapshot().style.clone()
    }

    pub fn settings_snapshot(&self) -> Settings {
        self.read_snapshot().settings.clone()
    }

    pub fn popup_backend(&self) -> PopupBackend {
        self.read_snapshot().settings.popup_backend
    }

    /// 按 `[apps]` 规则查某程序的默认中英状态。读锁内只做纯内存匹配。
    pub fn app_default(&self, program: &str) -> Option<bool> {
        let snap = self.read_snapshot();
        match_app(&snap.settings.apps, program)
    }
}

/// 把磁盘设置与命令行覆盖合成为最终候选窗样式。
pub fn style_from(settings: &Settings, overrides: &CliOverrides) -> Style {
    let theme = overrides
        .theme
        .clone()
        .unwrap_or_else(|| settings.theme.clone());
    Style {
        layout: overrides.layout.unwrap_or(settings.layout),
        cols: overrides.cols.unwrap_or(settings.cols),
        dark: theme.dark,
        theme,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn color_three_formats() {
        assert_eq!(
            parse_color("#fff"),
            Some(crate::render::argb(255, 255, 255, 255))
        );
        assert_eq!(
            parse_color("#1a1b26"),
            Some(crate::render::argb(255, 26, 27, 38))
        );
        // #AARRGGBB：alpha 在前
        assert_eq!(
            parse_color("#801a1b26"),
            Some(crate::render::argb(128, 26, 27, 38))
        );
        assert_eq!(parse_color("zzz"), None);
        assert_eq!(parse_color("#12345"), None);
    }

    #[test]
    fn ini_parse_sections_and_keys() {
        let ini = Ini::parse(
            "# 注释\n[InputPanel]\nNormalColor=#a9b1d6\n\n[InputPanel/TextMargin]\nLeft=12\nRight=12\n",
        );
        assert_eq!(ini.get("InputPanel", "NormalColor"), Some("#a9b1d6"));
        // 段名大小写不敏感
        assert_eq!(ini.get("inputpanel", "NormalColor"), Some("#a9b1d6"));
        assert_eq!(ini.i32("InputPanel/TextMargin", "Left", 0), 12);
        assert!(ini.is_fcitx());
    }

    #[test]
    fn fcitx_theme_mapping() {
        let ini = Ini::parse(
            "[InputPanel]\n\
             NormalColor=#a9b1d6\n\
             HighlightCandidateColor=#1a1b26\n\
             HighlightBackgroundColor=#7aa2f7\n\
             [InputPanel/TextMargin]\nLeft=12\n\
             [InputPanel/ContentMargin]\nLeft=6\nTop=6\n\
             [InputPanel/Background]\nColor=#1a1b26\nBorderColor=#292e42\nBorderWidth=2\n\
             [InputPanel/Background/Margin]\nLeft=2\nTop=2\n\
             [InputPanel/Highlight/Margin]\nTop=5\n",
        );
        let t = Theme::from_fcitx(&ini, "omarchy");
        assert_eq!(t.colors.text, crate::render::argb(255, 0xa9, 0xb1, 0xd6));
        assert_eq!(t.colors.accent, crate::render::argb(255, 0x7a, 0xa2, 0xf7));
        assert_eq!(
            t.colors.sel_text,
            crate::render::argb(255, 0x1a, 0x1b, 0x26)
        );
        // 内边距是 ContentMargin + Background/Margin 叠加
        assert_eq!(t.metrics.pad_x, 8);
        assert_eq!(t.metrics.pad_y, 8);
        assert_eq!(t.metrics.item_pad_x, 12);
        assert_eq!(t.metrics.hl_pad_y, 5);
        assert_eq!(t.metrics.border_w, 2);
        // 深色背景判定为 dark 主题
        assert!(t.dark);
        // 新色槽完整映射：高亮块底色同步到 sel_bg 与派生强调槽
        assert_eq!(t.colors.sel_bg, t.colors.accent);
        assert_eq!(t.colors.preedit, t.colors.accent);
        assert_eq!(t.colors.preedit_caret, t.colors.accent);
        assert_eq!(t.colors.selected_bar, t.colors.accent);
        assert_eq!(t.colors.number, t.colors.text);
        assert_eq!(t.colors.sel_number, t.colors.sel_text);
        // 新度量保持默认
        assert_eq!(t.metrics.font_size, 15);
        assert!(t.metrics.show_header);
        assert!(t.metrics.show_shadow);
        assert!(!t.metrics.show_selected_bar);
    }

    #[test]
    fn xime_format_only_overrides_written_keys() {
        let ini = Ini::parse("[colors]\nbg=#112233\n[metrics]\npad_x=20\n");
        let t = Theme::from_xime(&ini, "t");
        assert_eq!(t.colors.bg, crate::render::argb(255, 0x11, 0x22, 0x33));
        // 没写的 key 保持默认主题（plasma_light）的度量
        assert_eq!(t.metrics.pad_x, 20);
        assert_eq!(t.metrics.pad_y, plasma_metrics().pad_y);
    }

    #[test]
    fn apps_section_exact_and_wildcard() {
        let ini = Ini::parse(
            "[apps]\n\
             konsole = en\n\
             WorkBuddy = zh\n\
             code* = en\n",
        );
        let mut s = Settings::default();
        s.apply(&ini, Path::new("."));
        assert_eq!(s.app_default("konsole"), Some(false));
        assert_eq!(s.app_default("/usr/bin/konsole"), Some(false));
        assert_eq!(s.app_default("WorkBuddy"), Some(true));
        assert_eq!(s.app_default("workbuddy"), Some(true));
        // 尾通配
        assert_eq!(s.app_default("code-insiders"), Some(false));
        // 没配的返回 None，调用方回退全局
        assert_eq!(s.app_default("kate"), None);
    }

    #[test]
    fn apps_wps_rule_matches_kwin_class() {
        // 用户按设置页/文档写 wps = zh，KWin 推来的却是 wpsoffice。
        let ini = Ini::parse("[apps]\nwps = zh\n");
        let mut s = Settings::default();
        s.apply(&ini, Path::new("."));
        for program in ["wps", "wpsoffice", "/usr/bin/wps", "et", "wpp", "wpspdf"] {
            assert_eq!(
                s.app_default(program),
                Some(true),
                "{program} 应命中 wps 规则"
            );
        }
        assert_eq!(s.app_default("konsole"), None, "别的应用不受影响");

        // 反向兼容：以前手写成 wpsoffice = zh 的配置也要生效。
        let ini = Ini::parse("[apps]\nwpsoffice = en\n");
        let mut s = Settings::default();
        s.apply(&ini, Path::new("."));
        assert_eq!(s.app_default("wpsoffice"), Some(false));
        assert_eq!(s.app_default("wps"), Some(false));
    }

    #[test]
    fn apps_exact_beats_wildcard_regardless_of_order() {
        // 精确名必须压过通配，且与两条规则谁先写无关（散列表顺序不稳定）
        let ini = Ini::parse(
            "[apps]\n\
             code* = en\n\
             code-insiders = zh\n",
        );
        let mut s = Settings::default();
        s.apply(&ini, Path::new("."));
        assert_eq!(s.app_default("code-insiders"), Some(true), "精确名优先");
        assert_eq!(s.app_default("code"), Some(false), "只有通配命中");
    }

    #[test]
    fn apps_longer_prefix_wins_among_wildcards() {
        let ini = Ini::parse(
            "[apps]\n\
             work* = en\n\
             workbuddy* = zh\n",
        );
        let mut s = Settings::default();
        s.apply(&ini, Path::new("."));
        assert_eq!(s.app_default("workbuddy"), Some(true), "长前缀更具体");
        assert_eq!(s.app_default("workrave"), Some(false), "短前缀兜底");
    }

    #[test]
    fn apps_section_bad_value_skipped() {
        let ini = Ini::parse("[apps]\nkate = maybe\ngedit = zh\n");
        let mut s = Settings::default();
        s.apply(&ini, Path::new("."));
        assert_eq!(s.app_default("kate"), None, "无法识别的值应跳过");
        assert_eq!(s.app_default("gedit"), Some(true));
    }

    #[test]
    fn default_theme_matches_hardcoded() {
        let d = Metrics::default();
        assert_eq!(
            (
                d.pad_x,
                d.pad_y,
                d.item_pad_x,
                d.item_gap,
                d.row_gap,
                d.radius
            ),
            (
                crate::popup::PAD_X,
                crate::popup::PAD_Y,
                crate::popup::ITEM_PAD_X,
                crate::popup::ITEM_GAP,
                crate::popup::ROW_GAP,
                crate::popup::RADIUS
            )
        );
        assert_eq!(
            (
                d.pad_x,
                d.pad_y,
                d.item_pad_x,
                d.item_gap,
                d.row_gap,
                d.radius
            ),
            (4, 4, 8, 2, 1, 10)
        );
        assert_eq!((d.hl_radius, d.hl_pad_y, d.border_w), (6, 1, 1));
        assert_eq!((d.font_size, d.opacity, d.min_width), (15, 100, 0));
        assert!(d.show_header && d.show_preedit && d.show_page_number && d.show_shadow);
        assert!(!d.show_selected_bar && !d.number_with_dot);
        assert_eq!(Theme::default().colors, Theme::light().colors);
        assert_eq!(Theme::dark().colors, colors(true));
    }

    fn slots(c: Colors) -> [u32; 11] {
        [
            c.bg,
            c.border,
            c.text,
            c.number,
            c.accent,
            c.sel_bg,
            c.sel_text,
            c.sel_number,
            c.preedit,
            c.preedit_caret,
            c.selected_bar,
        ]
    }

    #[test]
    fn builtin_theme_palettes_exact() {
        // KDE Plasma Breeze Light & Breeze Dark
        assert_eq!(
            slots(Theme::plasma_light().colors),
            [
                argb(250, 0xFC, 0xFC, 0xFC),
                argb(56, 0x23, 0x26, 0x29),
                argb(255, 0x23, 0x26, 0x29),
                argb(255, 0x70, 0x7D, 0x8A),
                argb(255, 0x29, 0x80, 0xB9),
                argb(255, 0x29, 0x80, 0xB9),
                argb(255, 255, 255, 255),
                argb(214, 255, 255, 255),
                argb(255, 0x29, 0x80, 0xB9),
                argb(255, 0x3D, 0xAE, 0xE9),
                argb(255, 0x3D, 0xAE, 0xE9),
            ]
        );
        assert_eq!(
            slots(Theme::plasma_dark().colors),
            [
                argb(250, 0x2A, 0x2E, 0x32),
                argb(46, 0xFC, 0xFC, 0xFC),
                argb(255, 0xEF, 0xF0, 0xF1),
                argb(255, 0xA1, 0xA9, 0xB1),
                argb(255, 0x3D, 0xAE, 0xE9),
                argb(255, 0x29, 0x80, 0xB9),
                argb(255, 255, 255, 255),
                argb(214, 255, 255, 255),
                argb(255, 0x3D, 0xAE, 0xE9),
                argb(255, 0x3D, 0xAE, 0xE9),
                argb(255, 0x3D, 0xAE, 0xE9),
            ]
        );
        assert_eq!(Theme::dark().colors, colors(true));
        assert_eq!(Theme::dark().name, "dark");
        assert!(Theme::dark().dark);
        assert_eq!(Theme::plasma_light().metrics, plasma_metrics());
        assert!(!Theme::plasma_light().dark);
        assert!(Theme::plasma_dark().dark);

        // Omarchy Tokyo Night
        let om = Theme::omarchy_default();
        assert_eq!(
            slots(om.colors),
            [
                argb(252, 0x1A, 0x1B, 0x26),
                argb(255, 0x3B, 0x42, 0x61),
                argb(255, 0xC0, 0xCA, 0xF5),
                argb(255, 0x73, 0x7A, 0xA2),
                argb(255, 0x7A, 0xA2, 0xF7),
                argb(255, 0x7A, 0xA2, 0xF7),
                argb(255, 0x1A, 0x1B, 0x26),
                argb(196, 0x1A, 0x1B, 0x26),
                argb(255, 0x7A, 0xA2, 0xF7),
                argb(255, 0x7D, 0xCF, 0xFF),
                argb(255, 0x7D, 0xCF, 0xFF),
            ]
        );
        assert!(om.dark);
        assert_eq!(om.metrics, omarchy_metrics());
    }

    #[test]
    fn plasma_custom_accent_and_omarchy_colors_toml() {
        // 默认 Breeze 蓝（61,174,233）保持微调色槽
        assert_eq!(
            Theme::plasma_with(false, Some((61, 174, 233))).colors,
            Theme::plasma_light().colors
        );
        // 自定义 Plasma 强调色（如紫 #9b59b6）应同步到选中块与拼音
        let purple = Theme::plasma_with(false, Some((0x9b, 0x59, 0xb6)));
        assert_eq!(purple.colors.accent, argb(255, 0x9b, 0x59, 0xb6));
        assert_eq!(purple.colors.sel_bg, argb(255, 0x9b, 0x59, 0xb6));
        assert_eq!(purple.colors.preedit, argb(255, 0x9b, 0x59, 0xb6));

        // kdeglobals 强调色解析
        assert_eq!(
            parse_kdeglobals_accent("[Colors:Selection]\nBackgroundNormal=155,89,182\n"),
            Some((155, 89, 182))
        );

        // Omarchy colors.toml 解析（如 Catppuccin / Gruvbox 切换）
        let toml = r##"
background = "#282828"
foreground = "#ebdbb2"
accent = "#fabd2f"
color8 = "#928374"
"##;
        let dyn_om = parse_omarchy_colors_toml(toml).expect("应解析 colors.toml");
        assert_eq!(dyn_om.name, "omarchy");
        assert!(dyn_om.dark);
        assert_eq!(dyn_om.colors.bg, argb(252, 0x28, 0x28, 0x28));
        assert_eq!(dyn_om.colors.text, argb(255, 0xeb, 0xdb, 0xb2));
        assert_eq!(dyn_om.colors.accent, argb(255, 0xfa, 0xbd, 0x2f));
        assert_eq!(dyn_om.colors.sel_text, argb(255, 0x28, 0x28, 0x28));
        assert_eq!(dyn_om.colors.number, argb(255, 0x92, 0x83, 0x74));
        assert_eq!(dyn_om.metrics, omarchy_metrics());
    }

    #[test]
    fn resolve_theme_builtin_names() {
        for (spec, expected_name) in [
            ("plasma", "plasma"),
            ("kde", "plasma"),
            ("breeze", "plasma"),
            ("omarchy", "omarchy"),
            ("light", "light"),
            ("dark", "dark"),
        ] {
            let t = resolve_theme(spec).expect("内置主题应可解析");
            assert_eq!(t.name, expected_name);
        }
        // 已移除的旧 5 套 MSIME 配色不再作为内置主题返回
        for removed in ["shuishan", "paper", "night", "ink", "no-such-theme-xyz"] {
            assert!(
                resolve_theme(removed).is_none(),
                "{removed} 不应再作为内置主题存在"
            );
        }
    }

    static DARK_ENV_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn detect_system_dark_helpers_and_priority() {
        assert_eq!(parse_dark_override("1"), Some(true));
        assert_eq!(parse_dark_override("true"), Some(true));
        assert_eq!(parse_dark_override("DARK"), Some(true));
        assert_eq!(parse_dark_override("0"), Some(false));
        assert_eq!(parse_dark_override("false"), Some(false));
        assert_eq!(parse_dark_override("light"), Some(false));
        assert_eq!(parse_dark_override("bogus"), None);

        assert_eq!(parse_gsettings_color_scheme("'prefer-dark'\n"), Some(true));
        assert_eq!(parse_gsettings_color_scheme("'default'"), Some(false));
        assert_eq!(parse_gsettings_color_scheme("'prefer-light'"), Some(false));
        assert_eq!(parse_gsettings_color_scheme(""), None);

        assert_eq!(
            parse_kdeglobals_dark("[Colors:Window]\nBackgroundNormal=35,38,41\n"),
            Some(true)
        );
        assert_eq!(
            parse_kdeglobals_dark("[Colors:Window]\nBackgroundNormal=239,240,241\n"),
            Some(false)
        );
        assert_eq!(
            parse_kdeglobals_dark("[Other]\nBackgroundNormal=1,2,3\n"),
            None
        );

        assert_eq!(
            parse_gtk_settings_dark("gtk-application-prefer-dark-theme=true\n"),
            Some(true)
        );
        assert_eq!(
            parse_gtk_settings_dark("gtk-theme-name=Adwaita-dark\n"),
            Some(true)
        );
        assert_eq!(
            parse_gtk_settings_dark("gtk-theme-name=Adwaita\n"),
            Some(false)
        );
        assert_eq!(parse_gtk_settings_dark(""), None);

        // 优先级与短路：覆盖值命中后不再查询后续来源
        assert!(!resolve_dark_choice(
            Some("light"),
            || panic!("gnome 不应被调用"),
            || panic!("kde 不应被调用"),
            || panic!("gtk 不应被调用")
        ));
        assert!(resolve_dark_choice(
            Some("dark"),
            || panic!("gnome 不应被调用"),
            || panic!("kde 不应被调用"),
            || panic!("gtk 不应被调用")
        ));
        // 无效覆盖值继续向下走
        assert!(resolve_dark_choice(
            Some("bogus"),
            || Some(true),
            || panic!("kde 不应被调用"),
            || panic!("gtk 不应被调用")
        ));
        assert!(!resolve_dark_choice(
            None,
            || Some(false),
            || panic!("kde 不应被调用"),
            || panic!("gtk 不应被调用")
        ));
        assert!(resolve_dark_choice(
            None,
            || None,
            || Some(true),
            || panic!("gtk 不应被调用")
        ));
        assert!(!resolve_dark_choice(None, || None, || Some(false), || None));
        assert!(resolve_dark_choice(None, || None, || None, || Some(true)));
        assert!(!resolve_dark_choice(None, || None, || None, || None));
    }

    #[test]
    fn detect_system_dark_reads_env_override() {
        let _g = DARK_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let prev = std::env::var_os("XIME_DARK");
        std::env::set_var("XIME_DARK", "dark");
        let dark = detect_system_dark();
        let dark_theme = Theme::plasma();
        std::env::set_var("XIME_DARK", "0");
        let light = detect_system_dark();
        std::env::set_var("XIME_DARK", "light");
        let light2 = detect_system_dark();
        let light_theme = Theme::plasma();
        match prev {
            Some(v) => std::env::set_var("XIME_DARK", v),
            None => std::env::remove_var("XIME_DARK"),
        }
        assert!(dark);
        assert!(dark_theme.dark);
        assert_eq!(dark_theme.name, "plasma");
        assert!(!light);
        assert!(!light2);
        assert!(!light_theme.dark);
        assert_eq!(light_theme.name, "plasma");
    }

    #[test]
    fn plasma_theme_and_resolve_follow_detection() {
        let _g = DARK_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let prev = std::env::var_os("XIME_DARK");
        std::env::set_var("XIME_DARK", "dark");
        let p_dark = Theme::plasma();
        let resolved_dark = resolve_theme("plasma").expect("plasma 主题应可解析");
        std::env::set_var("XIME_DARK", "false");
        let p_light = Theme::plasma();
        let resolved_light = resolve_theme("plasma").unwrap();
        match prev {
            Some(v) => std::env::set_var("XIME_DARK", v),
            None => std::env::remove_var("XIME_DARK"),
        }
        assert_eq!(p_dark.name, "plasma");
        assert!(p_dark.dark);
        assert_eq!(resolved_dark.name, "plasma");
        assert!(resolved_dark.dark);
        assert!(!p_light.dark);
        assert!(!resolved_light.dark);
    }

    #[test]
    fn settings_apply_new_metrics_and_toggles() {
        let ini = Ini::parse(
            "[xime]\n             theme = omarchy\n             show_header = false\n             show_selected_bar = true\n             show_shadow = false\n             show_preedit = false\n             show_page_number = false\n             number_with_dot = true\n             [metrics]\n             pad_x = 12\n             font_size = 21\n             opacity = 80\n             min_width = 180\n             show_header = true\n             show_selected_bar = false\n",
        );
        let mut s = Settings::default();
        s.apply(&ini, Path::new("."));
        assert_eq!(s.theme.name, "omarchy");
        let m = s.theme.metrics;
        assert_eq!(m.pad_x, 12);
        assert_eq!(m.pad_y, omarchy_metrics().pad_y);
        assert_eq!(m.font_size, 21);
        assert_eq!(m.opacity, 80);
        assert_eq!(m.min_width, 180);
        // [xime] 开关优先于 [metrics]
        assert!(!m.show_header);
        assert!(m.show_selected_bar);
        assert!(!m.show_shadow);
        assert!(!m.show_preedit);
        assert!(!m.show_page_number);
        assert!(m.number_with_dot);

        // 仅写 [metrics] 也要识别开关
        let ini2 = Ini::parse("[metrics]\nshow_header = false\nnumber_with_dot = true\n");
        let mut s2 = Settings::default();
        s2.apply(&ini2, Path::new("."));
        assert!(!s2.theme.metrics.show_header);
        assert!(s2.theme.metrics.number_with_dot);

        // 数值范围夹紧
        let ini3 = Ini::parse("[metrics]\nfont_size = 99\nopacity = 10\nmin_width = 9999\n");
        let mut s3 = Settings::default();
        s3.apply(&ini3, Path::new("."));
        assert_eq!(s3.theme.metrics.font_size, 28);
        assert_eq!(s3.theme.metrics.opacity, 50);
        assert_eq!(s3.theme.metrics.min_width, 640);
    }

    #[test]
    fn legacy_accent_config_derives_selected_bg_and_derived_slots() {
        let ini = Ini::parse("[xime]\ntheme = light\n[colors]\naccent = #336699\n");
        let mut s = Settings::default();
        s.apply(&ini, Path::new("."));
        let accent = argb(255, 0x33, 0x66, 0x99);
        let white = argb(255, 255, 255, 255);
        assert_eq!(s.theme.colors.accent, accent);
        assert_eq!(
            s.theme.colors.sel_bg, accent,
            "旧配置只写 accent 时选中底跟随 accent"
        );
        assert_eq!(s.theme.colors.sel_text, white, "旧配置默认选中文字为白色");
        assert_eq!(s.theme.colors.sel_number, white);
        assert_eq!(s.theme.colors.preedit, accent);
        assert_eq!(s.theme.colors.preedit_caret, accent);
        assert_eq!(s.theme.colors.selected_bar, accent);
        assert_eq!(s.theme.colors.bg, Theme::light().colors.bg);

        // 旧 selected_text 同时作用于选中序号
        let ini_old = Ini::parse(
            "[xime]\ntheme = light\n[colors]\naccent = #336699\nselected_text = #ffeeaa\n",
        );
        let mut s_old = Settings::default();
        s_old.apply(&ini_old, Path::new("."));
        assert_eq!(s_old.theme.colors.sel_text, argb(255, 0xff, 0xee, 0xaa));
        assert_eq!(s_old.theme.colors.sel_number, argb(255, 0xff, 0xee, 0xaa));
    }

    #[test]
    fn new_color_slots_parse_explicitly() {
        let ini = Ini::parse(
            "[xime]\n             theme = omarchy\n             [colors]\n             bg = #102030\n             border = #80405060\n             text = #a0b0c0\n             number = #708090\n             accent = #112233\n             selected_bg = #445566\n             selected_text = #ddeeff\n             selected_number = #010203\n             preedit = #040506\n             preedit_caret = #070809\n             selected_bar = #0a0b0c\n",
        );
        let mut s = Settings::default();
        s.apply(&ini, Path::new("."));
        let c = s.theme.colors;
        assert_eq!(c.bg, argb(255, 0x10, 0x20, 0x30));
        // 保持既有 #AARRGGBB（alpha 在前）语义
        assert_eq!(c.border, argb(0x80, 0x40, 0x50, 0x60));
        assert_eq!(c.text, argb(255, 0xa0, 0xb0, 0xc0));
        assert_eq!(c.number, argb(255, 0x70, 0x80, 0x90));
        assert_eq!(c.accent, argb(255, 0x11, 0x22, 0x33));
        assert_eq!(c.sel_bg, argb(255, 0x44, 0x55, 0x66));
        assert_eq!(c.sel_text, argb(255, 0xdd, 0xee, 0xff));
        assert_eq!(c.sel_number, argb(255, 0x01, 0x02, 0x03));
        assert_eq!(c.preedit, argb(255, 0x04, 0x05, 0x06));
        assert_eq!(c.preedit_caret, argb(255, 0x07, 0x08, 0x09));
        assert_eq!(c.selected_bar, argb(255, 0x0a, 0x0b, 0x0c));

        // 短别名 sel_bg / sel_text / sel_number 也可用
        let ini2 =
            Ini::parse("[colors]\nsel_bg = #010203\nsel_text = #040506\nsel_number = #070809\n");
        let mut s2 = Settings::default();
        s2.apply(&ini2, Path::new("."));
        assert_eq!(s2.theme.colors.sel_bg, argb(255, 1, 2, 3));
        assert_eq!(s2.theme.colors.sel_text, argb(255, 4, 5, 6));
        assert_eq!(s2.theme.colors.sel_number, argb(255, 7, 8, 9));
    }

    #[test]
    fn from_xime_parses_new_colors_and_metrics() {
        let ini = Ini::parse(
            "[xime]\ndark = true\n             [colors]\naccent = #112233\nselected_bg = #445566\nnumber = #778899\n             preedit = #aabbcc\npreedit_caret = #ddeeff\nselected_bar = #010203\nselected_number = #040506\n             [metrics]\nfont_size = 22\nopacity = 70\nmin_width = 160\nshow_header = false\nshow_preedit = false\nshow_page_number = false\nshow_selected_bar = true\nshow_shadow = false\nnumber_with_dot = true\n",
        );
        let t = Theme::from_xime(&ini, "custom");
        assert!(t.dark);
        assert_eq!(t.name, "custom");
        assert_eq!(t.colors.accent, argb(255, 0x11, 0x22, 0x33));
        assert_eq!(t.colors.sel_bg, argb(255, 0x44, 0x55, 0x66));
        assert_eq!(t.colors.number, argb(255, 0x77, 0x88, 0x99));
        assert_eq!(t.colors.preedit, argb(255, 0xaa, 0xbb, 0xcc));
        assert_eq!(t.colors.preedit_caret, argb(255, 0xdd, 0xee, 0xff));
        assert_eq!(t.colors.selected_bar, argb(255, 0x01, 0x02, 0x03));
        assert_eq!(t.colors.sel_number, argb(255, 0x04, 0x05, 0x06));
        let m = t.metrics;
        assert_eq!((m.font_size, m.opacity, m.min_width), (22, 70, 160));
        assert!(!m.show_header);
        assert!(!m.show_preedit);
        assert!(!m.show_page_number);
        assert!(m.show_selected_bar);
        assert!(!m.show_shadow);
        assert!(m.number_with_dot);
    }

    fn stamp_tmp_dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("xime-stamp-test-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn stamp_changes_on_same_length_atomic_rename() {
        let d = stamp_tmp_dir("rename");
        let p = d.join("config.ini");
        std::fs::write(&p, "konsole = zh\n").unwrap();
        let before = stamp_paths(std::slice::from_ref(&p));

        // 与 settings/model.rs 的保存方式一致：先写临时文件，再原子 rename。
        // 内容长度相同、同一秒内完成，只有 inode / 纳秒时间戳能区分。
        let tmp = d.join("config.ini.tmp");
        std::fs::write(&tmp, "konsole = en\n").unwrap();
        std::fs::rename(&tmp, &p).unwrap();

        let after = stamp_paths(std::slice::from_ref(&p));
        assert_ne!(before, after, "同秒等长改写（tmp→rename）必须改变指纹");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn stamp_distinguishes_missing_and_empty_file() {
        let d = stamp_tmp_dir("missing");
        let missing = d.join("config.ini");
        let empty = d.join("empty.ini");
        std::fs::write(&empty, "").unwrap();
        assert_ne!(
            stamp_paths(std::slice::from_ref(&missing)),
            stamp_paths(std::slice::from_ref(&empty)),
            "文件不存在与存在但为空应得到不同指纹"
        );
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn config_store_preserves_cli_overrides_across_reload() {
        let base = Settings::default();
        let overrides = CliOverrides {
            layout: Some(Layout::Vertical),
            cols: Some(5),
            theme: Some(Theme::dark()),
        };
        let store = ConfigStore::from_settings(base.clone(), overrides);
        let style = store.style();
        assert_eq!(style.layout, Layout::Vertical);
        assert_eq!(style.cols, 5);
        assert!(style.dark);

        let mut next = base;
        next.layout = Layout::Grid;
        next.cols = 9;
        next.theme = Theme::light();
        assert!(store.replace_for_test(next));

        let style = store.style();
        assert_eq!(style.layout, Layout::Vertical, "CLI --popup 应压过磁盘配置");
        assert_eq!(style.cols, 5, "CLI --popup-cols 应压过磁盘配置");
        assert!(style.dark, "CLI --theme 应压过磁盘配置");
    }

    #[test]
    fn config_store_bumps_apps_gen_only_when_apps_change() {
        let store = ConfigStore::from_settings(Settings::default(), CliOverrides::default());
        let g0 = store.generation();
        let a0 = store.apps_generation();

        let mut style_only = store.settings_snapshot();
        style_only.layout = Layout::Grid;
        style_only.cols = 4;
        assert!(store.replace_for_test(style_only));
        assert!(store.generation() > g0);
        assert_eq!(store.apps_generation(), a0, "仅外观变化不应递增 apps_gen");

        let mut apps_only = store.settings_snapshot();
        apps_only.apps.push(AppRule {
            pattern: "konsole".into(),
            chinese: false,
        });
        assert!(store.replace_for_test(apps_only));
        assert!(store.apps_generation() > a0, "[apps] 变化必须递增 apps_gen");

        let g2 = store.generation();
        let a2 = store.apps_generation();
        assert!(
            !store.replace_for_test(store.settings_snapshot()),
            "相同配置不应再递增 generation"
        );
        assert_eq!(store.generation(), g2);
        assert_eq!(store.apps_generation(), a2);
    }

    #[test]
    fn config_store_throttles_maybe_reload_and_allows_force_reload() {
        let current = Arc::new(Mutex::new(Settings::default()));
        let stamp = Arc::new(AtomicU64::new(1));
        let loader = {
            let current = current.clone();
            Box::new(move || current.lock().unwrap().clone())
        };
        let stamper = {
            let stamp = stamp.clone();
            Box::new(move || stamp.load(Ordering::SeqCst))
        };
        let store = ConfigStore::with_loader(loader, stamper, CliOverrides::default());

        assert!(!store.maybe_reload(), "指纹未变不应重载");

        current.lock().unwrap().cols = 7;
        stamp.store(2, Ordering::SeqCst);
        assert!(!store.maybe_reload(), "400ms 节流窗口内应直接返回");

        assert!(store.force_reload(), "force_reload 应绕过节流");
        assert_eq!(store.style().cols, 7);

        std::thread::sleep(Duration::from_millis(450));
        current.lock().unwrap().cols = 8;
        stamp.store(3, Ordering::SeqCst);
        assert!(store.maybe_reload(), "节流窗口过后应检测到新指纹并重载");
        assert_eq!(store.style().cols, 8);
    }
}
