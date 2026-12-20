//! MSIME `skin.toml` 皮肤包：零依赖 TOML 子集解析、CSS 颜色、主题叠加与目录加载。
//!
//! 只识别候选窗需要的字段；完整社区皮肤包里的装饰图、背景图、工具栏、动效、
//! license 等扩展段全部静默跳过，缺图不会导致加载失败。

use std::path::{Path, PathBuf};

use crate::config::{Metrics, Theme};
use crate::popup::Colors;
use crate::render::argb;

/// 皮肤包约定的清单文件名。
pub const SKIN_FILE_NAME: &str = "skin.toml";

/// 一组明暗模式下的颜色槽原始值（`None` 表示未设置，沿用 `base`）。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SkinPalette {
    pub surface: Option<u32>,
    pub border: Option<u32>,
    pub text: Option<u32>,
    pub candidate_text: Option<u32>,
    pub number: Option<u32>,
    pub accent: Option<u32>,
    pub selected: Option<u32>,
    pub selected_text: Option<u32>,
    pub selected_number: Option<u32>,
    pub preedit_text: Option<u32>,
    pub preedit_caret: Option<u32>,
    pub selected_bar: Option<u32>,
    pub show_selected_bar: Option<bool>,
}

/// `[candidate_window]` 中的几何参数（逻辑像素）。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SkinGeometry {
    pub min_width_dip: Option<f64>,
    pub corner_radius_dip: Option<f64>,
    pub item_corner_radius_dip: Option<f64>,
    pub padding_dip: Option<f64>,
    pub border_width_dip: Option<f64>,
    pub show_selected_bar: Option<bool>,
}

/// 解析后的皮肤清单元数据。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SkinManifest {
    pub schema_version: Option<i32>,
    pub id: String,
    pub name: String,
    pub version: String,
    pub author: String,
    pub base: String,
    pub layouts: Vec<String>,
    pub themes: Vec<String>,
    pub geometry: SkinGeometry,
    pub light: SkinPalette,
    pub dark: SkinPalette,
}

/// 去掉行尾注释，但跳过双引号/单引号字符串内部的 `#`。
fn strip_comment(line: &str) -> &str {
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for (i, ch) in line.char_indices() {
        match quote {
            Some('"') => {
                if escaped {
                    escaped = false;
                } else if ch == '\\' {
                    escaped = true;
                } else if ch == '"' {
                    quote = None;
                }
            }
            Some(_) => {
                if ch == '\'' {
                    quote = None;
                }
            }
            None => {
                if ch == '"' || ch == '\'' {
                    quote = Some(ch);
                } else if ch == '#' {
                    return &line[..i];
                }
            }
        }
    }
    line
}

/// 解析 TOML 字符串（双引号支持基本转义，单引号为字面量）。
fn parse_toml_string(s: &str) -> Option<String> {
    let t = s.trim();
    let q = t.chars().next()?;
    if q != '"' && q != '\'' {
        return None;
    }
    if t.len() < 2 || !t.ends_with(q) {
        return None;
    }
    let inner = &t[1..t.len() - 1];
    if q == '\'' {
        return Some(inner.to_string());
    }
    let mut out = String::with_capacity(inner.len());
    let mut esc = false;
    for ch in inner.chars() {
        if esc {
            out.push(match ch {
                'n' => '\n',
                't' => '\t',
                'r' => '\r',
                '\\' => '\\',
                '"' => '"',
                '\'' => '\'',
                other => other,
            });
            esc = false;
        } else if ch == '\\' {
            esc = true;
        } else {
            out.push(ch);
        }
    }
    if esc {
        out.push('\\');
    }
    Some(out)
}

/// 解析字符串数组，如 `["horizontal", "vertical"]`。
fn parse_string_array(s: &str) -> Option<Vec<String>> {
    let t = s.trim();
    let inner = t.strip_prefix('[')?.strip_suffix(']')?.trim();
    if inner.is_empty() {
        return Some(Vec::new());
    }
    let mut out = Vec::new();
    let mut start = 0usize;
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for (i, ch) in inner.char_indices() {
        match quote {
            Some('"') => {
                if escaped {
                    escaped = false;
                } else if ch == '\\' {
                    escaped = true;
                } else if ch == '"' {
                    quote = None;
                }
            }
            Some(_) => {
                if ch == '\'' {
                    quote = None;
                }
            }
            None => {
                if ch == '"' || ch == '\'' {
                    quote = Some(ch);
                } else if ch == ',' {
                    let part = inner[start..i].trim();
                    if !part.is_empty() {
                        out.push(parse_toml_string(part)?);
                    }
                    start = i + ch.len_utf8();
                }
            }
        }
    }
    if quote.is_some() {
        return None;
    }
    let tail = inner[start..].trim();
    if !tail.is_empty() {
        out.push(parse_toml_string(tail)?);
    }
    Some(out)
}

fn parse_int(s: &str) -> Option<i32> {
    s.trim().parse::<i32>().ok()
}

fn parse_f64_value(s: &str) -> Option<f64> {
    let cleaned: String = s.trim().chars().filter(|c| *c != '_').collect();
    let v = cleaned.parse::<f64>().ok()?;
    v.is_finite().then_some(v)
}

fn parse_bool_value(s: &str) -> Option<bool> {
    match s.trim().to_ascii_lowercase().as_str() {
        "true" | "1" => Some(true),
        "false" | "0" => Some(false),
        _ => None,
    }
}

/// 解析 CSS 颜色并返回预乘 ARGB8888。
///
/// 支持 `transparent`、`#RGB`、`#RGBA`、`#RRGGBB`、`#RRGGBBAA`（alpha 在后）、
/// `rgb(r, g, b)` 与 `rgba(r, g, b, a)`。与 `config::parse_color` 的
/// `#AARRGGBB` 语义不同，这里遵循 CSS / MSIME 约定。
pub fn parse_css_color(s: &str) -> Option<u32> {
    let t = s.trim();
    if t.is_empty() {
        return None;
    }
    if t.eq_ignore_ascii_case("transparent") {
        return Some(argb(0, 0, 0, 0));
    }
    if let Some(hex) = t.strip_prefix('#') {
        if !hex.chars().all(|c| c.is_ascii_hexdigit()) {
            return None;
        }
        let nib = |i: usize| u32::from_str_radix(&hex[i..i + 1], 16).ok();
        let byte = |i: usize| u32::from_str_radix(&hex[i..i + 2], 16).ok();
        let (r, g, b, a) = match hex.len() {
            3 => {
                let r = nib(0)? * 17;
                let g = nib(1)? * 17;
                let b = nib(2)? * 17;
                (r, g, b, 255)
            }
            4 => {
                let r = nib(0)? * 17;
                let g = nib(1)? * 17;
                let b = nib(2)? * 17;
                let a = nib(3)? * 17;
                (r, g, b, a)
            }
            6 => {
                let r = byte(0)?;
                let g = byte(2)?;
                let b = byte(4)?;
                (r, g, b, 255)
            }
            8 => {
                // alpha 在后：#RRGGBBAA
                let r = byte(0)?;
                let g = byte(2)?;
                let b = byte(4)?;
                let a = byte(6)?;
                (r, g, b, a)
            }
            _ => return None,
        };
        return Some(argb(a as u8, r as u8, g as u8, b as u8));
    }

    let open = t.find('(')?;
    if !t.ends_with(')') {
        return None;
    }
    let name = t[..open].trim().to_ascii_lowercase();
    let args = t[open + 1..t.len() - 1].trim();
    let parts: Vec<&str> = args.split(',').map(|p| p.trim()).collect();
    match name.as_str() {
        "rgb" if parts.len() == 3 => {
            let r = parse_css_byte(parts[0])?;
            let g = parse_css_byte(parts[1])?;
            let b = parse_css_byte(parts[2])?;
            Some(argb(255, r, g, b))
        }
        "rgba" if parts.len() == 4 => {
            let r = parse_css_byte(parts[0])?;
            let g = parse_css_byte(parts[1])?;
            let b = parse_css_byte(parts[2])?;
            let a = parse_css_alpha(parts[3])?;
            Some(argb(a, r, g, b))
        }
        _ => None,
    }
}

fn parse_css_byte(part: &str) -> Option<u8> {
    let v: i32 = part.trim().parse().ok()?;
    (0..=255).contains(&v).then_some(v as u8)
}

fn parse_css_alpha(part: &str) -> Option<u8> {
    let p = part.trim();
    if let Some(pct) = p.strip_suffix('%') {
        let v: f64 = pct.trim().parse().ok()?;
        if !v.is_finite() || !(0.0..=100.0).contains(&v) {
            return None;
        }
        return Some((v / 100.0 * 255.0).round() as u8);
    }
    let v: f64 = p.parse().ok()?;
    if !v.is_finite() || !(0.0..=1.0).contains(&v) {
        return None;
    }
    Some((v * 255.0).round() as u8)
}

/// 把预乘颜色还原为非预乘 RGBA 分量。
fn unpremul(c: u32) -> (u8, u8, u8, u8) {
    let a = (c >> 24) & 0xFF;
    if a == 0 {
        return (0, 0, 0, 0);
    }
    let un = |v: u32| (((v * 255 + a / 2) / a).min(255)) as u8;
    (
        a as u8,
        un((c >> 16) & 0xFF),
        un((c >> 8) & 0xFF),
        un(c & 0xFF),
    )
}

fn opaque_rgb(c: u32) -> u32 {
    let (_, r, g, b) = unpremul(c);
    argb(255, r, g, b)
}

fn with_alpha(c: u32, alpha: u8) -> u32 {
    let (_, r, g, b) = unpremul(c);
    argb(alpha, r, g, b)
}

/// WCAG 2 相对亮度（sRGB 线性化）。
fn relative_luminance(r: u8, g: u8, b: u8) -> f64 {
    let lin = |c: u8| {
        let s = c as f64 / 255.0;
        if s <= 0.03928 {
            s / 12.92
        } else {
            ((s + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * lin(r) + 0.7152 * lin(g) + 0.0722 * lin(b)
}

fn contrast_ratio(a: u32, b: u32) -> f64 {
    let (_, ar, ag, ab) = unpremul(a);
    let (_, br, bg, bb) = unpremul(b);
    let la = relative_luminance(ar, ag, ab);
    let lb = relative_luminance(br, bg, bb);
    let (hi, lo) = if la >= lb { (la, lb) } else { (lb, la) };
    (hi + 0.05) / (lo + 0.05)
}

/// 在不透明选中底上按 WCAG 2 对比度从 `#FFFFFF` / `#1A1A1A` 中选更清晰的前景。
pub fn readable_selected_text(sel_bg: u32) -> u32 {
    let white = argb(255, 255, 255, 255);
    let ink = argb(255, 0x1A, 0x1A, 0x1A);
    if contrast_ratio(sel_bg, white) >= contrast_ratio(sel_bg, ink) {
        white
    } else {
        ink
    }
}

fn assign_color(slot: &mut Option<u32>, val: &str) {
    // TOML 里颜色通常写成字符串（如 `"#2C7A4B"`），先去掉引号再按 CSS 解析。
    let owned;
    let raw = match parse_toml_string(val) {
        Some(s) => {
            owned = s;
            owned.as_str()
        }
        None => val.trim(),
    };
    if let Some(c) = parse_css_color(raw) {
        *slot = Some(c);
    }
}

fn parse_palette_key(p: &mut SkinPalette, key: &str, val: &str) {
    match key {
        "surface" => assign_color(&mut p.surface, val),
        "border" => assign_color(&mut p.border, val),
        "text" => assign_color(&mut p.text, val),
        "candidate_text" => assign_color(&mut p.candidate_text, val),
        "number" => assign_color(&mut p.number, val),
        "accent" => assign_color(&mut p.accent, val),
        "selected" => assign_color(&mut p.selected, val),
        "selected_text" => assign_color(&mut p.selected_text, val),
        "selected_number" => assign_color(&mut p.selected_number, val),
        "preedit_text" => assign_color(&mut p.preedit_text, val),
        "preedit_caret" => assign_color(&mut p.preedit_caret, val),
        "selected_bar" => assign_color(&mut p.selected_bar, val),
        "show_selected_bar" => {
            if let Some(b) = parse_bool_value(val) {
                p.show_selected_bar = Some(b);
            }
        }
        _ => {}
    }
}

/// 解析 `skin.toml` 文本。未知段与未知键静默忽略。
pub fn parse(text: &str) -> SkinManifest {
    let mut m = SkinManifest::default();
    let mut section = String::new();
    for raw in text.lines() {
        let line = strip_comment(raw).trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') {
            if let Some(end) = line.find(']') {
                if end > 1 {
                    section = line[1..end].trim().to_ascii_lowercase();
                }
            }
            continue;
        }
        let Some((key, val)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let val = val.trim();
        match section.as_str() {
            "" => match key {
                "schema_version" => {
                    if let Some(v) = parse_int(val) {
                        m.schema_version = Some(v);
                    }
                }
                "id" => {
                    if let Some(v) = parse_toml_string(val) {
                        m.id = v;
                    }
                }
                "name" => {
                    if let Some(v) = parse_toml_string(val) {
                        m.name = v;
                    }
                }
                "version" => {
                    if let Some(v) = parse_toml_string(val) {
                        m.version = v;
                    }
                }
                "author" => {
                    if let Some(v) = parse_toml_string(val) {
                        m.author = v;
                    }
                }
                "base" => {
                    if let Some(v) = parse_toml_string(val) {
                        m.base = v;
                    }
                }
                _ => {}
            },
            "supports" => match key {
                "layouts" => {
                    if let Some(v) = parse_string_array(val) {
                        m.layouts = v;
                    }
                }
                "themes" => {
                    if let Some(v) = parse_string_array(val) {
                        m.themes = v;
                    }
                }
                _ => {}
            },
            "candidate_window" => match key {
                "min_width_dip" | "min_width" => {
                    m.geometry.min_width_dip = parse_f64_value(val);
                }
                "corner_radius_dip" | "corner_radius" => {
                    m.geometry.corner_radius_dip = parse_f64_value(val);
                }
                "item_corner_radius_dip" | "item_corner_radius" => {
                    m.geometry.item_corner_radius_dip = parse_f64_value(val);
                }
                "padding_dip" | "padding" => {
                    m.geometry.padding_dip = parse_f64_value(val);
                }
                "border_width_dip" | "border_width" => {
                    m.geometry.border_width_dip = parse_f64_value(val);
                }
                "show_selected_bar" => {
                    m.geometry.show_selected_bar = parse_bool_value(val);
                }
                _ => {}
            },
            "candidate.light" => parse_palette_key(&mut m.light, key, val),
            "candidate.dark" => parse_palette_key(&mut m.dark, key, val),
            // 其余未知段（装饰图、背景、toolbar、animation、license 等）静默跳过
            _ => {}
        }
    }
    m
}

impl SkinManifest {
    /// `[supports].themes` 只声明单一明暗模式时返回该模式。
    fn supported_mode(&self) -> Option<bool> {
        let has_light = self
            .themes
            .iter()
            .any(|t| t.trim().eq_ignore_ascii_case("light"));
        let has_dark = self
            .themes
            .iter()
            .any(|t| t.trim().eq_ignore_ascii_case("dark"));
        match (has_light, has_dark) {
            (true, false) => Some(false),
            (false, true) => Some(true),
            _ => None,
        }
    }

    fn theme_name(&self) -> String {
        if !self.id.trim().is_empty() {
            self.id.trim().to_string()
        } else if !self.name.trim().is_empty() {
            self.name.trim().to_string()
        } else {
            "skin".to_string()
        }
    }

    /// 合成最终主题：按 `base` 继承，叠加当前明暗模式色槽，推导选中态并夹紧几何。
    pub fn to_theme(&self, dark: bool) -> Theme {
        let base_key = self.base.trim().to_ascii_lowercase();
        let base_fixed = match base_key.as_str() {
            "omarchy" | "dark" => Some(true),
            "light" => Some(false),
            _ => None,
        };
        let effective_dark = match (self.supported_mode(), base_fixed) {
            (Some(forced), _) => forced,
            (None, Some(fixed)) => fixed,
            (None, None) => dark,
        };

        // 未知基底（fluent/wechat/旧别名等）统一兜底 plasma（按 effective_dark 选 Breeze 明暗）。
        let (mut theme, base_is_system) = match base_key.as_str() {
            "omarchy" => (Theme::omarchy_default(), false),
            "plasma" => (
                if effective_dark {
                    Theme::plasma_dark()
                } else {
                    Theme::plasma_light()
                },
                true,
            ),
            "light" => (Theme::plasma_light(), false),
            "dark" => (Theme::plasma_dark(), false),
            _ => {
                let mut t = Theme::plasma_light();
                t.name = "plasma".into();
                t.dark = effective_dark;
                t.colors = crate::popup::colors(effective_dark);
                t.metrics = Metrics::default();
                (t, true)
            }
        };
        theme.name = self.theme_name();
        theme.dark = effective_dark;

        let palette = if effective_dark {
            &self.dark
        } else {
            &self.light
        };
        let mut c: Colors = theme.colors;

        if let Some(v) = palette.text {
            c.text = v;
        }
        if let Some(v) = palette.candidate_text {
            c.text = v;
        }
        if let Some(v) = palette.surface {
            c.bg = v;
        }
        if let Some(v) = palette.border {
            c.border = v;
        }
        if let Some(v) = palette.number {
            c.number = v;
        }
        if let Some(v) = palette.selected {
            c.sel_bg = v;
        }
        if let Some(v) = palette.selected_number {
            c.sel_number = v;
        }
        if let Some(v) = palette.preedit_text {
            c.preedit = v;
        }
        if let Some(v) = palette.preedit_caret {
            c.preedit_caret = v;
        }
        if let Some(v) = palette.selected_bar {
            c.selected_bar = v;
        }

        let accent_set = palette.accent.is_some();
        if let Some(v) = palette.accent {
            c.accent = v;
        }
        if accent_set {
            if palette.preedit_text.is_none() {
                c.preedit = c.accent;
            }
            if palette.preedit_caret.is_none() {
                c.preedit_caret = c.accent;
            }
            if palette.selected_bar.is_none() {
                c.selected_bar = c.accent;
            }
            if palette.selected.is_none() {
                // 仅设 accent：system 基底用实心 accent，其余内置基底派生 14% 浅底。
                c.sel_bg = if base_is_system {
                    opaque_rgb(c.accent)
                } else {
                    with_alpha(c.accent, 0x24)
                };
            }
        }

        if let Some(v) = palette.selected_text {
            c.sel_text = v;
            if palette.selected_number.is_none() {
                c.sel_number = v;
            }
        } else if (c.sel_bg >> 24) & 0xFF >= 217 {
            // 不透明选中底未指定前景：自动选高对比度文字并派生 82% alpha 序号。
            let fg = readable_selected_text(c.sel_bg);
            c.sel_text = fg;
            if palette.selected_number.is_none() {
                c.sel_number = with_alpha(fg, 0xD1);
            }
        }

        theme.colors = c;

        let clamp_i = |v: f64, lo: i32, hi: i32| -> i32 {
            if !v.is_finite() {
                return lo;
            }
            let rounded = v.round();
            if rounded <= lo as f64 {
                lo
            } else if rounded >= hi as f64 {
                hi
            } else {
                rounded as i32
            }
        };
        let m = &mut theme.metrics;
        if let Some(v) = self.geometry.min_width_dip {
            m.min_width = clamp_i(v, 0, 640);
        }
        if let Some(v) = self.geometry.corner_radius_dip {
            m.radius = clamp_i(v, 0, 40);
        }
        if let Some(v) = self.geometry.item_corner_radius_dip {
            m.hl_radius = clamp_i(v, 0, 40);
        }
        if let Some(v) = self.geometry.padding_dip {
            let p = clamp_i(v, 0, 32);
            m.pad_x = p;
            m.pad_y = p;
            m.item_pad_x = (p * 2).clamp(0, 64);
        }
        if let Some(v) = self.geometry.border_width_dip {
            m.border_w = clamp_i(v, 0, 8);
        }
        if let Some(v) = palette
            .show_selected_bar
            .or(self.geometry.show_selected_bar)
        {
            m.show_selected_bar = v;
        }

        theme
    }
}

/// 皮肤目录搜索路径（用户配置优先，其次用户数据，最后系统共享）。
pub fn skin_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let config_base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")));
    if let Some(base) = config_base {
        dirs.push(base.join("xime/skins"));
    }
    let data_base = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")));
    if let Some(base) = data_base {
        dirs.push(base.join("xime/skins"));
    }
    dirs.push(PathBuf::from("/usr/share/xime/skins"));
    dirs
}

/// 校验皮肤 id，拒绝空串、路径分隔符、`..`、NUL 与隐藏目录。
pub fn is_valid_skin_id(id: &str) -> bool {
    if id.is_empty() || id.starts_with('.') {
        return false;
    }
    if id.contains("..") || id.contains('\0') {
        return false;
    }
    !id.contains('/') && !id.contains('\\')
}

/// 按 id 在皮肤目录中查找 `skin.toml`。
pub fn find_skin(id: &str) -> Option<PathBuf> {
    if !is_valid_skin_id(id) {
        return None;
    }
    for dir in skin_dirs() {
        let p = dir.join(id).join(SKIN_FILE_NAME);
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

/// 列出所有皮肤（同名以先出现的目录为准）。
pub fn list_skins() -> Vec<(String, PathBuf)> {
    let mut out: Vec<(String, PathBuf)> = Vec::new();
    for dir in skin_dirs() {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut entries: Vec<_> = rd.filter_map(|e| e.ok()).collect();
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            let id = e.file_name().to_string_lossy().to_string();
            if !is_valid_skin_id(&id) {
                continue;
            }
            let path = e.path().join(SKIN_FILE_NAME);
            if !path.is_file() {
                continue;
            }
            if !out.iter().any(|(n, _)| *n == id) {
                out.push((id, path));
            }
        }
    }
    out
}

/// 从磁盘路径加载 `skin.toml`。`id` 缺失时按目录名 / 文件名回退推断。
pub fn load_skin_file(path: &Path) -> Option<SkinManifest> {
    let text = std::fs::read_to_string(path).ok()?;
    let mut m = parse(&text);
    if m.id.trim().is_empty() {
        let inferred = if path.file_name().and_then(|s| s.to_str()) == Some(SKIN_FILE_NAME) {
            path.parent()
                .and_then(|p| p.file_name())
                .and_then(|s| s.to_str())
        } else {
            path.file_stem().and_then(|s| s.to_str())
        };
        if let Some(id) = inferred {
            if is_valid_skin_id(id) {
                m.id = id.to_string();
            }
        }
    }
    Some(m)
}

/// 按 id 加载皮肤清单。
pub fn load_skin_by_id(id: &str) -> Option<SkinManifest> {
    let p = find_skin(id)?;
    load_skin_file(&p)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Theme;
    use crate::popup::colors;
    use std::sync::Mutex;

    static XDG_LOCK: Mutex<()> = Mutex::new(());

    const SAMPLE: &str = r##"
# 顶部注释，字符串里的 # 不能被截断
schema_version = 1
id = "custom-skin"
name = "自定义 # 皮肤"
version = "1.0.0"
author = 'Someone'
base = "omarchy"

[supports]
layouts = ["horizontal", "vertical"]
themes = ["dark"]

[candidate_window]
min_width_dip = 176
corner_radius_dip = 12.0
item_corner_radius_dip = 6
padding_dip = 5
border_width_dip = 2
image = "assets/nine_patch.png" # 未知键忽略

[candidate_window.decoration]
top_strip = "header.png"
color = "#FFFFFF"

[candidate_window.background]
image = "bg.png"

[candidate.dark]
surface = "#2C7A4B" # 行尾注释
border = "#FFFFFF33"
text = "#F0F0F0"
candidate_text = "#E0E0E0"
number = "#9FB5A3"
accent = "#7FE08E"
selected = "rgba(127, 224, 142, 0.55)"
selected_text = "#102015"
selected_number = "#D1F0D8"
preedit_text = "rgb(127, 224, 142)"
preedit_caret = "#7FE08E"
selected_bar = "#7FE08E"
show_selected_bar = true

[toolbar]
show = true
icon = "logo.png"

[animation]
duration_ms = 120.5
enabled = false

[license]
text = "MIT"
"##;

    #[test]
    fn parse_static_skin_with_quoted_hash_and_extensions() {
        let m = parse(SAMPLE);
        assert_eq!(m.schema_version, Some(1));
        assert_eq!(m.id, "custom-skin");
        assert_eq!(m.name, "自定义 # 皮肤");
        assert_eq!(m.version, "1.0.0");
        assert_eq!(m.author, "Someone");
        assert_eq!(m.base, "omarchy");
        assert_eq!(m.layouts, vec!["horizontal", "vertical"]);
        assert_eq!(m.themes, vec!["dark"]);
        assert_eq!(m.geometry.min_width_dip, Some(176.0));
        assert_eq!(m.geometry.corner_radius_dip, Some(12.0));
        assert_eq!(m.geometry.item_corner_radius_dip, Some(6.0));
        assert_eq!(m.geometry.padding_dip, Some(5.0));
        assert_eq!(m.geometry.border_width_dip, Some(2.0));
        assert_eq!(m.dark.surface, parse_css_color("#2C7A4B"));
        assert_eq!(m.dark.accent, parse_css_color("#7FE08E"));
        assert_eq!(m.dark.selected, Some(argb(140, 127, 224, 142)));
        assert_eq!(m.dark.show_selected_bar, Some(true));
        // 未知段不污染解析结果
        assert_eq!(m.light, SkinPalette::default());
        let th = m.to_theme(true);
        assert_eq!(th.name, "custom-skin");
        assert!(th.dark);
        assert_eq!(th.colors.bg, argb(255, 0x2C, 0x7A, 0x4B));
        assert_eq!(th.colors.border, argb(0x33, 0xFF, 0xFF, 0xFF));
        // candidate_text 覆盖 text 作为候选正文
        assert_eq!(th.colors.text, argb(255, 0xE0, 0xE0, 0xE0));
        assert_eq!(th.colors.preedit, argb(255, 127, 224, 142));
        assert_eq!(th.metrics.min_width, 176);
        assert_eq!(th.metrics.radius, 12);
        assert_eq!(th.metrics.hl_radius, 6);
        assert_eq!(
            (th.metrics.pad_x, th.metrics.pad_y, th.metrics.item_pad_x),
            (5, 5, 10)
        );
        assert_eq!(th.metrics.border_w, 2);
        assert!(th.metrics.show_selected_bar);
    }

    #[test]
    fn css_color_formats() {
        assert_eq!(parse_css_color("transparent"), Some(argb(0, 0, 0, 0)));
        assert_eq!(parse_css_color(" #abc "), Some(argb(255, 0xaa, 0xbb, 0xcc)));
        // #RGBA：alpha 在后
        assert_eq!(parse_css_color("#f08a"), Some(argb(0xaa, 0xff, 0x00, 0x88)));
        assert_eq!(
            parse_css_color("#1a1b26"),
            Some(argb(255, 0x1a, 0x1b, 0x26))
        );
        // #RRGGBBAA：alpha 在后（不同于 config::parse_color 的 #AARRGGBB）
        assert_eq!(
            parse_css_color("#1a1b2680"),
            Some(argb(0x80, 0x1a, 0x1b, 0x26))
        );
        assert_eq!(
            parse_css_color("rgb(44, 122, 75)"),
            Some(argb(255, 44, 122, 75))
        );
        assert_eq!(
            parse_css_color("rgba( 44 , 122 , 75 , 0.5 )"),
            Some(argb(128, 44, 122, 75))
        );
        assert_eq!(parse_css_color("RGBA(0,0,0,1)"), Some(argb(255, 0, 0, 0)));
        assert_eq!(parse_css_color("rgba(0,0,0,0)"), Some(argb(0, 0, 0, 0)));

        assert_eq!(parse_css_color(""), None);
        assert_eq!(parse_css_color("#12345"), None);
        assert_eq!(parse_css_color("#gggggg"), None);
        assert_eq!(parse_css_color("rgb(256, 0, 0)"), None);
        assert_eq!(parse_css_color("rgb(1, 2)"), None);
        assert_eq!(parse_css_color("rgba(1, 2, 3, 1.5)"), None);
        assert_eq!(parse_css_color("hsl(0, 0%, 0%)"), None);
        assert_eq!(parse_css_color("not-a-color"), None);
    }

    #[test]
    fn accent_only_derives_selected_by_base() {
        let mut m = parse("base = \"system\"\n[candidate.light]\naccent = \"#7FE08E\"\n");
        let accent = argb(255, 0x7F, 0xE0, 0x8E);
        let th = m.to_theme(false);
        assert_eq!(th.colors.accent, accent);
        assert_eq!(
            th.colors.sel_bg, accent,
            "system 基底仅设 accent 时为实心选中底"
        );
        assert_eq!(th.colors.preedit, accent);
        assert_eq!(th.colors.preedit_caret, accent);
        assert_eq!(th.colors.selected_bar, accent);

        m.base = "omarchy".into();
        let th = m.to_theme(false);
        assert!(th.dark, "omarchy 基底固定深色");
        // dark 模式未设 accent -> 沿用 base Omarchy 强调色
        assert_eq!(th.colors.accent, Theme::omarchy_default().colors.accent);

        let m2 = parse("base = \"omarchy\"\n[candidate.dark]\naccent = \"#7FE08E\"\n");
        let th2 = m2.to_theme(false);
        assert_eq!(th2.colors.sel_bg, argb(0x24, 0x7F, 0xE0, 0x8E));
        assert_eq!(th2.colors.preedit, argb(255, 0x7F, 0xE0, 0x8E));

        // 未知 Windows 基底（fluent）兜底 system
        let fluent = parse("base = \"fluent\"\n[candidate.light]\nsurface = \"#010203\"\n");
        let light = fluent.to_theme(false);
        assert!(!light.dark);
        assert_eq!(light.colors.bg, argb(255, 1, 2, 3));
        assert_eq!(light.colors.text, colors(false).text);
        let dark = fluent.to_theme(true);
        assert!(dark.dark);
        assert_eq!(dark.colors.text, colors(true).text);
        assert_eq!(dark.colors.bg, colors(true).bg);
    }

    #[test]
    fn opaque_selected_bg_derives_readable_text() {
        // 浅色不透明选中底 -> 自动取深色文字，并派生 82% alpha 序号
        let light_sel =
            parse("base = \"system\"\n[candidate.light]\nselected = \"#F7F5F0\"\n").to_theme(false);
        let ink = argb(255, 0x1A, 0x1A, 0x1A);
        assert_eq!(light_sel.colors.sel_text, ink);
        assert_eq!(light_sel.colors.sel_number, argb(0xD1, 0x1A, 0x1A, 0x1A));

        // 深色不透明选中底 -> 自动取白色文字
        let dark_sel =
            parse("base = \"system\"\n[candidate.light]\nselected = \"#1A2B3C\"\n").to_theme(false);
        let white = argb(255, 255, 255, 255);
        assert_eq!(dark_sel.colors.sel_text, white);
        assert_eq!(dark_sel.colors.sel_number, argb(0xD1, 255, 255, 255));

        // 显式 selected_text 不被覆盖；半透明选中底也不触发自动推导
        let explicit = parse(
            "base = \"light\"\n[candidate.light]\nselected = \"#FFFFFF\"\nselected_text = \"#123456\"\nselected_number = \"#654321\"\n",
        )
        .to_theme(false);
        assert_eq!(explicit.colors.sel_text, argb(255, 0x12, 0x34, 0x56));
        assert_eq!(explicit.colors.sel_number, argb(255, 0x65, 0x43, 0x21));

        let translucent =
            parse("base = \"light\"\n[candidate.light]\naccent = \"#2C7A4B\"\n").to_theme(false);
        // 14% 透明底（alpha 36 < 217）沿用 base 选中前景
        assert_eq!(translucent.colors.sel_bg, argb(0x24, 0x2C, 0x7A, 0x4B));
        assert_eq!((translucent.colors.sel_bg >> 24) & 0xFF, 0x24);

        // WCAG 辅助函数直接校验
        assert_eq!(readable_selected_text(argb(255, 255, 255, 255)), ink);
        assert_eq!(readable_selected_text(argb(255, 0, 0, 0)), white);
    }

    #[test]
    fn unknown_sections_and_keys_are_ignored() {
        let text = r##"
base = "system"
logo = "brand.png"
[candidate_window]
min_width_dip = 200
canvas = { left = 8 }
[candidate.light]
surface = "#FEFEFE"
unknown_slot = "#123456"
show_selected_bar = false
[theme.extra]
whatever = [1, 2, 3]
[license]
name = "OFL"
"##;
        let m = parse(text);
        let th = m.to_theme(false);
        assert_eq!(th.colors.bg, argb(255, 0xFE, 0xFE, 0xFE));
        assert_eq!(th.colors.text, colors(false).text);
        assert_eq!(th.metrics.min_width, 200);
        assert!(!th.metrics.show_selected_bar);
    }

    #[test]
    fn geometry_values_are_clamped() {
        let m = parse(
            "[candidate_window]\nmin_width_dip = 9999\ncorner_radius_dip = 999\nitem_corner_radius_dip = -5\npadding_dip = 100\nborder_width_dip = 99\n",
        );
        let th = m.to_theme(false);
        assert_eq!(th.metrics.min_width, 640);
        assert_eq!(th.metrics.radius, 40);
        assert_eq!(th.metrics.hl_radius, 0);
        assert_eq!(th.metrics.pad_x, 32);
        assert_eq!(th.metrics.pad_y, 32);
        assert_eq!(th.metrics.item_pad_x, 64);
        assert_eq!(th.metrics.border_w, 8);
    }

    #[test]
    fn skin_id_validation_rejects_traversal() {
        for ok in ["shuishan", "my-skin_1", "水杉", "a.b"] {
            assert!(is_valid_skin_id(ok), "{ok} 应为合法 id");
        }
        for bad in [
            "", ".", "..", "../etc", "a/b", "a\\b", "a\0b", ".hidden", "foo..bar",
        ] {
            assert!(!is_valid_skin_id(bad), "{bad:?} 应被拒绝");
        }
        assert!(find_skin("../etc").is_none());
        assert!(load_skin_by_id("../etc").is_none());
    }

    fn tmp_root(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("xime-skin-test-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn write_skin(root: &Path, id: &str, text: &str) -> PathBuf {
        let dir = root.join("xime/skins").join(id);
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join(SKIN_FILE_NAME);
        std::fs::write(&p, text).unwrap();
        p
    }

    struct EnvGuard {
        config: Option<std::ffi::OsString>,
        data: Option<std::ffi::OsString>,
    }

    impl EnvGuard {
        fn set(config: &Path, data: &Path) -> EnvGuard {
            let prev = EnvGuard {
                config: std::env::var_os("XDG_CONFIG_HOME"),
                data: std::env::var_os("XDG_DATA_HOME"),
            };
            std::env::set_var("XDG_CONFIG_HOME", config);
            std::env::set_var("XDG_DATA_HOME", data);
            prev
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            match &self.config {
                Some(v) => std::env::set_var("XDG_CONFIG_HOME", v),
                None => std::env::remove_var("XDG_CONFIG_HOME"),
            }
            match &self.data {
                Some(v) => std::env::set_var("XDG_DATA_HOME", v),
                None => std::env::remove_var("XDG_DATA_HOME"),
            }
        }
    }

    #[test]
    fn temp_directory_load_search_priority_and_resolve() {
        let _g = XDG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let root = tmp_root("load");
        let config_dir = root.join("config");
        let data_dir = root.join("data");
        let _env = EnvGuard::set(&config_dir, &data_dir);

        // 用户配置目录优先于用户数据目录
        write_skin(
            &config_dir,
            "alpha",
            "id = \"alpha\"\n[candidate.light]\nsurface = \"#010203\"\n",
        );
        write_skin(
            &data_dir,
            "alpha",
            "id = \"alpha\"\n[candidate.light]\nsurface = \"#AABBCC\"\n",
        );
        write_skin(
            &data_dir,
            "beta",
            "base = \"fluent\"\n[candidate.light]\nsurface = \"#112233\"\n",
        );
        // 非法目录（隐藏目录 / 缺 skin.toml）应被忽略
        std::fs::create_dir_all(data_dir.join("xime/skins/.hidden")).unwrap();
        std::fs::write(
            data_dir.join("xime/skins/.hidden/skin.toml"),
            "id = \"hidden\"\n",
        )
        .unwrap();
        std::fs::create_dir_all(data_dir.join("xime/skins/empty")).unwrap();

        let dirs = skin_dirs();
        assert_eq!(dirs[0], config_dir.join("xime/skins"));
        assert_eq!(dirs[1], data_dir.join("xime/skins"));

        let found_alpha = find_skin("alpha").unwrap();
        assert!(found_alpha.starts_with(&config_dir));
        assert!(find_skin("beta").unwrap().starts_with(&data_dir));
        assert!(find_skin("missing").is_none());

        let listed: Vec<String> = list_skins().into_iter().map(|(id, _)| id).collect();
        assert_eq!(listed, vec!["alpha", "beta"]);

        let manifest = load_skin_by_id("alpha").unwrap();
        assert_eq!(manifest.id, "alpha");
        assert_eq!(manifest.to_theme(false).colors.bg, argb(255, 1, 2, 3));

        // 清单缺 id 时由目录名推断
        let no_id = write_skin(
            &config_dir,
            "gamma",
            "[candidate.light]\nsurface = \"#445566\"\n",
        );
        let m = load_skin_file(&no_id).unwrap();
        assert_eq!(m.id, "gamma");
        assert_eq!(m.to_theme(false).name, "gamma");

        // config::resolve_theme 接入：skin:<id> / 直接路径 / 短名 / 未知基底
        let t = crate::config::resolve_theme("skin:beta").expect("skin:beta 应可解析");
        assert_eq!(t.name, "beta");
        assert_eq!(t.colors.bg, argb(255, 0x11, 0x22, 0x33));

        let t_path = crate::config::resolve_theme(no_id.to_str().unwrap()).unwrap();
        assert_eq!(t_path.name, "gamma");
        assert_eq!(t_path.colors.bg, argb(255, 0x44, 0x55, 0x66));

        let t_short = crate::config::resolve_theme("alpha").unwrap();
        assert_eq!(t_short.colors.bg, argb(255, 1, 2, 3));

        assert!(crate::config::resolve_theme("skin:../alpha").is_none());
        assert!(crate::config::resolve_theme("skin:missing").is_none());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn supports_themes_can_force_mode() {
        // base 固定深色但皮肤只支持 light -> 选中 light 配色
        let m = parse(
            "base = \"omarchy\"\n[supports]\nthemes = [\"light\"]\n[candidate.light]\nsurface = \"#FFFFFF\"\n[candidate.dark]\nsurface = \"#000000\"\n",
        );
        let th = m.to_theme(true);
        assert!(!th.dark);
        assert_eq!(th.colors.bg, argb(255, 255, 255, 255));

        // base=system 时只支持 dark 强制深色
        let m2 = parse(
            "base = \"system\"\n[supports]\nthemes = [\"dark\"]\n[candidate.dark]\nsurface = \"#222222\"\n",
        );
        let th2 = m2.to_theme(false);
        assert!(th2.dark);
        assert_eq!(th2.colors.bg, argb(255, 0x22, 0x22, 0x22));
    }
}
