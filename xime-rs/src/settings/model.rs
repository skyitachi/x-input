//! 设置文档：设置页的唯一真相。
//!
//! # 为什么单独一层
//!
//! 设置页的界面将来可能换（Slint → GTK4/libadwaita、Qt/Kirigami、Web），
//! 但「有哪些项可以改、改成什么值算合法、怎么落回 config.ini」跟界面无关。
//! 把这件事收在这一个模块里，换 UI 时只需要另写一个渲染器，别的都不动。
//!
//! # 保存为什么是「增量 patch」而不是重写全文
//!
//! `config.ini` 是用户手写的文件，里面有注释、有空行、有别人加的段。
//! 设置页把它整体重写一遍，等于把用户写的东西全抹了——这是设置界面最
//! 容易造成真实损失的地方。所以这里只动被改的那几行：定位 `[段]` 里的
//! `键=` 行替换值，找不到就插在该段末尾，段不存在才追加新段。
//! 其余字节原样保留，写盘前先备份成 `config.ini.bak`。

use std::path::{Path, PathBuf};

use crate::config::{self, AppRule, PopupBackend, Settings};
use crate::popup::Layout;

/// 设置项的稳定 id。
///
/// 取的就是「段.键」的写法，所以 id 本身就是存储位置，不需要额外的翻译表；
/// 反过来，任何 UI 后端只要认出 id 就知道该显示什么、改完往哪写。
pub mod id {
    pub const LAYOUT: &str = "xime.layout";
    pub const COLS: &str = "xime.cols";
    pub const THEME: &str = "xime.theme";
    pub const POPUP_BACKEND: &str = "xime.popup_backend";
    /// 首行拼音与页码开关
    pub const SHOW_HEADER: &str = "xime.show_header";
    /// 选中项左侧 3px 竖条开关
    pub const SHOW_SELECTED_BAR: &str = "xime.show_selected_bar";
    /// 卡片柔和外阴影开关
    pub const SHOW_SHADOW: &str = "xime.show_shadow";
    /// 正文字号（10..=28）
    pub const FONT_SIZE: &str = "xime.font_size";
    /// 整个 `[apps]` 段，值是 `[程序名, 中英]` 的表
    pub const APPS: &str = "apps";

    /// 以下只读，不参与保存
    pub const DIAG_VERSION: &str = "diag.version";
    pub const DIAG_FOCUS: &str = "diag.focus";
    pub const DIAG_HOOKS: &str = "diag.hooks";
    pub const DIAG_CONFIG: &str = "diag.config";
    pub const DIAG_MEMORY: &str = "diag.memory";
    /// 当前正在使用的输入法（运行时检测）
    pub const DIAG_ACTIVE_IM: &str = "diag.active_im";
}

/// 一个设置项的值。故意做得比 `Settings` 更“扁平”：
/// 视图层拿到的是这个枚举，而不是 `Settings` 里的具体类型，
/// 所以视图不需要知道 `Layout` 有几个变体、`PopupBackend` 怎么序列化。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Value {
    /// 当前没有布尔项，但枚举要能表达——否则加「开机自启」这类项时
    /// 视图层就得多一种特判。
    #[allow(dead_code)]
    Bool(bool),
    Int(i64),
    Text(String),
    /// 选项 id。写回时用这个 id，显示名由 schema 提供。
    Choice(String),
    /// 表格：每行若干列。用于 `[apps]` 这类可变长的列表。
    Table(Vec<Vec<String>>),
}

impl Value {
    pub fn as_str(&self) -> &str {
        match self {
            Value::Text(s) | Value::Choice(s) => s,
            Value::Bool(_) | Value::Int(_) | Value::Table(_) => "",
        }
    }

    pub fn as_int(&self) -> i64 {
        match self {
            Value::Int(n) => *n,
            _ => 0,
        }
    }

    pub fn as_bool(&self) -> bool {
        match self {
            Value::Bool(b) => *b,
            Value::Text(s) | Value::Choice(s) => parse_bool_text(s).unwrap_or(false),
            Value::Int(n) => *n != 0,
            Value::Table(_) => false,
        }
    }

    pub fn as_table(&self) -> &[Vec<String>] {
        match self {
            Value::Table(rows) => rows,
            _ => &[],
        }
    }
}

/// 设置文档。持有解析后的设置与磁盘上的原文。
pub struct SettingsDoc {
    /// 用户配置文件路径。保存只写这里。
    path: PathBuf,
    /// 磁盘上的原文。patch 在它上面做，保存成功后同步更新。
    original: String,
    /// 当前编辑中的值。
    pub settings: Settings,
    /// 主题写回用短名（保留 `skin:` / `fcitx:` / 文件路径等外部写法）。
    theme_spec: String,
    /// 打开面板时的基线，用来判断“到底改没改”。
    baseline: Settings,
    /// 打开面板时的主题写法基线。
    baseline_theme_spec: String,
}

impl SettingsDoc {
    /// 读取当前的设置。用户目录优先，`/etc` 只作为兜底——
    /// 展示的是合并后的最终结果，但保存只写用户目录。
    pub fn load() -> SettingsDoc {
        let path = config::config_dir()
            .map(|d| d.join("config.ini"))
            .unwrap_or_else(|| PathBuf::from("/dev/null"));
        let original = std::fs::read_to_string(&path).unwrap_or_default();
        // 先在用户目录那份文件上解析一遍，再用 Settings::load() 覆盖成
        // 「系统 → 用户 → 环境变量」合并后的最终结果：界面展示的是合并结果，
        // 但保存只往用户目录那份上打补丁。
        let mut doc = SettingsDoc::from_text(path, &original);
        doc.settings = Settings::load();
        doc.baseline = doc.settings.clone();
        doc.theme_spec = theme_spec_from_text(&doc.original, &doc.settings);
        doc.baseline_theme_spec = doc.theme_spec.clone();
        doc
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// 从「给定路径 + 给定文本」构造，不碰磁盘。
    ///
    /// 测试要一份可写、又不该污染用户 `~/.config` 的文档，靠这个构造。
    /// 顺带也是将来「导入配置 / 另存为」的入口：解析逻辑只有这一处。
    pub fn from_text(path: PathBuf, text: &str) -> SettingsDoc {
        let mut settings = Settings::default();
        settings.apply(
            &config::Ini::parse(text),
            path.parent().unwrap_or(Path::new(".")),
        );
        let theme_spec = theme_spec_from_text(text, &settings);
        SettingsDoc {
            path,
            original: text.to_string(),
            baseline: settings.clone(),
            baseline_theme_spec: theme_spec.clone(),
            theme_spec,
            settings,
        }
    }

    /// 有没有未保存的改动。
    pub fn is_dirty(&self) -> bool {
        self.settings != self.baseline || self.theme_spec != self.baseline_theme_spec
    }

    /// 读一个设置项。未知 id 返回 `None`，让视图层自己决定怎么表现
    /// （通常是不显示，而不是显示一个空控件）。
    pub fn get(&self, id: &str) -> Option<Value> {
        match id {
            id::LAYOUT => Some(Value::Choice(self.settings.layout.name().to_string())),
            id::COLS => Some(Value::Int(self.settings.cols as i64)),
            id::THEME => Some(Value::Choice(self.theme_spec())),
            id::POPUP_BACKEND => Some(Value::Choice(
                self.settings.popup_backend.label().to_string(),
            )),
            id::SHOW_HEADER => Some(Value::Bool(self.settings.theme.metrics.show_header)),
            id::SHOW_SELECTED_BAR => {
                Some(Value::Bool(self.settings.theme.metrics.show_selected_bar))
            }
            id::SHOW_SHADOW => Some(Value::Bool(self.settings.theme.metrics.show_shadow)),
            id::FONT_SIZE => Some(Value::Int(self.settings.theme.metrics.font_size as i64)),
            id::APPS => Some(Value::Table(
                self.settings
                    .apps
                    .iter()
                    .map(|r| vec![r.pattern.clone(), mode_word(r.chinese).to_string()])
                    .collect(),
            )),
            _ => None,
        }
    }

    /// 改一个设置项。值不合法就返回 Err 并保持原值——
    /// 视图层负责把 Err 显示成一行提示，而不是静默吞掉。
    pub fn set(&mut self, id: &str, v: Value) -> Result<(), String> {
        match id {
            id::LAYOUT => {
                let s = v.as_str();
                self.settings.layout =
                    Layout::parse(s).ok_or_else(|| format!("未知的候选窗布局：{s}"))?;
            }
            id::COLS => {
                let n = v.as_int();
                if !(1..=9).contains(&n) {
                    return Err(format!("列数要在 1..9 之间，收到 {n}"));
                }
                self.settings.cols = n as usize;
            }
            id::THEME => {
                let s = v.as_str().trim();
                if s.is_empty() {
                    return Err("主题名不能为空".into());
                }
                self.settings.theme = config::resolve_theme(s).ok_or_else(|| {
                    format!("找不到主题：{s}（可选 plasma / omarchy、skin:皮肤名 或 fcitx:主题名）")
                })?;
                self.theme_spec = s.to_string();
            }
            id::POPUP_BACKEND => {
                let s = v.as_str();
                self.settings.popup_backend =
                    PopupBackend::parse(s).ok_or_else(|| format!("未知的候选窗后端：{s}"))?;
            }
            id::SHOW_HEADER | id::SHOW_SELECTED_BAR | id::SHOW_SHADOW => {
                let Some(on) = parse_bool_value(&v) else {
                    return Err(format!("开关只接受开/关（true/false、on/off），收到 {v:?}"));
                };
                let m = &mut self.settings.theme.metrics;
                match id {
                    id::SHOW_HEADER => m.show_header = on,
                    id::SHOW_SELECTED_BAR => m.show_selected_bar = on,
                    _ => m.show_shadow = on,
                }
            }
            id::FONT_SIZE => {
                let n = match &v {
                    Value::Int(n) => *n,
                    Value::Text(s) | Value::Choice(s) => s
                        .trim()
                        .parse::<i64>()
                        .map_err(|_| format!("字号需要整数，收到 {s}"))?,
                    other => return Err(format!("字号需要整数，收到 {other:?}")),
                };
                if !(10..=28).contains(&n) {
                    return Err(format!("字号要在 10..28 之间，收到 {n}"));
                }
                self.settings.theme.metrics.font_size = n as i32;
            }
            id::APPS => {
                // 表格有两种入口：富客户端后端（将来的 GTK TreeView）直接给
                // `Table`；命令行与 Slint 侧给的是 `a:en,b:zh` 这种编码字符串。
                // 两条都走 `parse_app_table`，校验规则只有一处。
                let rows = match &v {
                    Value::Table(rows) => rows.clone(),
                    Value::Text(s) => decode_rows(s),
                    other => return Err(format!("[apps] 收到不认识的类型：{other:?}")),
                };
                self.settings.apps = parse_app_table(&rows)?;
            }
            other => return Err(format!("未知的设置项：{other}")),
        }
        Ok(())
    }

    /// 写回 `config.ini`。返回实际写入的路径。
    ///
    /// 只 patch 与磁盘原值不同的键：这样用户只改了一处，文件里也只动一行，
    /// diff 干净，也不至于把默认值硬塞进原本没有这些键的配置里。
    pub fn save(&mut self) -> Result<PathBuf, String> {
        if !self.is_dirty() {
            return Ok(self.path.clone());
        }

        let mut text = self.original.clone();
        // 与打开面板时的基线比较，而不是与内置默认值比较：否则「删空 [apps]」
        // 或「把布局改回默认横排」这类操作会被误判为无变化，不写回 config.ini。
        let base = self.baseline.clone();

        // 主题要写回「名字」而不是解析后的结构（写 `light` 而不是一整张颜色表）
        if self.settings.layout != base.layout {
            text = patch_key(&text, "xime", "layout", self.settings.layout.name());
        }
        if self.settings.cols != base.cols {
            text = patch_key(&text, "xime", "cols", &self.settings.cols.to_string());
        }
        if self.settings.theme != base.theme || self.theme_spec != self.baseline_theme_spec {
            let spec = self.theme_spec();
            text = patch_key(&text, "xime", "theme", &spec);
        }
        if self.settings.popup_backend != base.popup_backend {
            let spec = self.settings.popup_backend.label();
            text = patch_key(&text, "xime", "popup_backend", spec);
        }
        let bm = &base.theme.metrics;
        let cm = &self.settings.theme.metrics;
        if cm.show_header != bm.show_header {
            text = patch_key(&text, "xime", "show_header", bool_word(cm.show_header));
        }
        if cm.show_selected_bar != bm.show_selected_bar {
            text = patch_key(
                &text,
                "xime",
                "show_selected_bar",
                bool_word(cm.show_selected_bar),
            );
        }
        if cm.show_shadow != bm.show_shadow {
            text = patch_key(&text, "xime", "show_shadow", bool_word(cm.show_shadow));
        }
        if cm.font_size != bm.font_size {
            text = patch_key(&text, "xime", "font_size", &cm.font_size.to_string());
        }
        if self.settings.apps != base.apps {
            text = replace_section(&text, "apps", &apps_section_body(&self.settings.apps));
        }

        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir)
                .map_err(|e| format!("建目录 {} 失败：{e}", dir.display()))?;
        }
        // 备份原文件。只在原文件非空时备份，避免把空文件盖掉之前那份好的备份。
        if !self.original.is_empty() {
            let bak = self.path.with_extension("ini.bak");
            let _ = std::fs::write(&bak, &self.original);
        }
        // 原子写：先写临时文件再 rename，中途被打断也不会留下半截配置。
        let tmp = self.path.with_extension("ini.tmp");
        std::fs::write(&tmp, &text).map_err(|e| format!("写 {} 失败：{e}", tmp.display()))?;
        std::fs::rename(&tmp, &self.path)
            .map_err(|e| format!("重命名到 {} 失败：{e}", self.path.display()))?;

        self.original = text;
        self.baseline = self.settings.clone();
        self.baseline_theme_spec = self.theme_spec.clone();
        Ok(self.path.clone())
    }

    /// 丢弃未保存的改动。
    pub fn revert(&mut self) {
        self.settings = self.baseline.clone();
        self.theme_spec = self.baseline_theme_spec.clone();
    }

    /// 主题写回用的短名。自定义主题保留 `skin:ID` / `fcitx:名字` / 路径写法。
    fn theme_spec(&self) -> String {
        self.theme_spec.clone()
    }
}

/// 从配置原文取 `[xime] theme` 的写法；没写或写的是已移除的旧内置名时，退回解析后的主题名。
///
/// 外部皮肤（`skin:ID` / `fcitx:名字` / 文件路径）必须原样保留：
/// 打开设置页不能把用户手写的主题覆盖掉。
fn theme_spec_from_text(text: &str, settings: &Settings) -> String {
    let ini = config::Ini::parse(text);
    if let Some(v) = ini.get("xime", "theme") {
        let t = v.trim();
        let is_external = t.starts_with("skin:")
            || t.starts_with("fcitx:")
            || t.contains('/')
            || t.ends_with(".toml")
            || t.ends_with(".ini")
            || t.ends_with(".conf");
        if !t.is_empty() && (is_external || config::resolve_theme(t).is_some()) {
            return t.to_string();
        }
    }
    settings.theme.name.clone()
}

/// 宽松布尔文本：设置页 UI 传 on/off，命令行可写 true/false、1/0、开/关。
pub(crate) fn parse_bool_text(s: &str) -> Option<bool> {
    match s.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "on" | "yes" | "开" => Some(true),
        "0" | "false" | "off" | "no" | "关" => Some(false),
        _ => None,
    }
}

fn parse_bool_value(v: &Value) -> Option<bool> {
    match v {
        Value::Bool(b) => Some(*b),
        Value::Int(n) => Some(*n != 0),
        Value::Text(s) | Value::Choice(s) => parse_bool_text(s),
        Value::Table(_) => None,
    }
}

fn bool_word(b: bool) -> &'static str {
    if b {
        "true"
    } else {
        "false"
    }
}

fn mode_word(chinese: bool) -> &'static str {
    if chinese {
        "zh"
    } else {
        "en"
    }
}

/// 把 `a:en,b:zh` 拆成表格行。与 `apps_section_body` 的产出互为逆运算。
///
/// 用冒号和逗号而不是 JSON：这两个字符都不会出现在程序名与 zh/en 里，
/// 而 JSON 需要序列化库，为一个设置表格引依赖不划算。
fn decode_rows(s: &str) -> Vec<Vec<String>> {
    s.split(',')
        .filter(|row| !row.trim().is_empty())
        .map(|row| match row.split_once(':') {
            Some((p, m)) => vec![p.trim().to_string(), m.trim().to_string()],
            // 只给了程序名就按「不填默认值」处理，由 parse_app_table 报错，
            // 不在这里猜成 en 或 zh。
            None => vec![row.trim().to_string(), String::new()],
        })
        .collect()
}

/// 校验并转换 `[apps]` 表格。
///
/// 规则：程序名非空、不含空白（空格会跟 ini 的 `=` 分隔打架）；
/// 中英列只认 zh/en 及其同义词，与 `config::apply` 的解析保持一致。
fn parse_app_table(rows: &[Vec<String>]) -> Result<Vec<AppRule>, String> {
    use std::collections::BTreeMap;

    // BTreeMap 天然按 pattern 排序，且后写入覆盖先写入：同一程序反复添加
    // 只保留最后一条规则，不会在 config.ini 里写出两行冲突配置。
    let mut out: BTreeMap<String, bool> = BTreeMap::new();
    for (i, row) in rows.iter().enumerate() {
        let pattern = row.first().map(|s| s.trim()).unwrap_or("");
        let mode = row.get(1).map(|s| s.trim()).unwrap_or("");
        // 完全空的行是用户点了「添加」还没填，直接跳过而不是报错——
        // 输到一半就弹红字很烦人。
        if pattern.is_empty() && mode.is_empty() {
            continue;
        }
        if pattern.is_empty() {
            return Err(format!("第 {} 行：程序名不能为空", i + 1));
        }
        if pattern.chars().any(|c| c.is_whitespace()) {
            return Err(format!("第 {} 行：程序名不能含空格（{pattern}）", i + 1));
        }
        let chinese = match mode.to_ascii_lowercase().as_str() {
            "zh" | "chinese" | "cn" | "中" | "中文" => true,
            "en" | "english" | "英" | "英文" => false,
            other => {
                return Err(format!(
                    "第 {} 行：中英只能是 zh 或 en，收到 {other}",
                    i + 1
                ))
            }
        };
        out.insert(pattern.to_ascii_lowercase(), chinese);
    }
    Ok(out
        .into_iter()
        .map(|(pattern, chinese)| AppRule { pattern, chinese })
        .collect())
}

/// 生成 `[apps]` 段的正文（不含段头）。
fn apps_section_body(apps: &[AppRule]) -> String {
    let mut s = String::new();
    for r in apps {
        s.push_str(&format!("{} = {}\n", r.pattern, mode_word(r.chinese)));
    }
    s
}

// ---------------------------------------------------------------------------
// ini 增量编辑
// ---------------------------------------------------------------------------

/// 把 `[section]` 段里的 `key` 改成 `value`，其余行一个字节都不动。
///
/// 三种情况：键已存在 → 替换该行；段存在但没这个键 → 插到段末尾；
/// 段也不存在 → 文件末尾追加。
fn patch_key(text: &str, section: &str, key: &str, value: &str) -> String {
    let trailing = text.is_empty() || text.ends_with('\n');
    let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
    let sec_lc = section.to_ascii_lowercase();
    let key_lc = key.to_ascii_lowercase();

    let mut cur = String::new();
    let mut hit: Option<usize> = None;
    let mut section_end: Option<usize> = None;
    let mut section_seen = false;

    for (i, raw) in lines.iter().enumerate() {
        let t = raw.trim();
        if let Some(rest) = t.strip_prefix('[') {
            if let Some(end) = rest.find(']') {
                cur = rest[..end].trim().to_ascii_lowercase();
                if cur == sec_lc {
                    section_seen = true;
                    // 段头之后就是候选插入点，段内每行会再往后推
                    section_end = Some(i + 1);
                }
                continue;
            }
        }
        if cur == sec_lc && !t.starts_with('#') && !t.starts_with(';') {
            section_end = Some(i + 1);
            if let Some((k, _)) = t.split_once('=') {
                if k.trim().to_ascii_lowercase() == key_lc {
                    hit = Some(i);
                }
            }
        }
    }

    if let Some(i) = hit {
        lines[i] = format!("{key} = {value}");
    } else if let Some(at) = section_end {
        lines.insert(at, format!("{key} = {value}"));
    } else if !section_seen {
        let mut s = lines.join("\n");
        if !s.is_empty() {
            s.push('\n');
        }
        s.push_str(&format!("\n[{section}]\n{key} = {value}\n"));
        return s;
    }

    let mut s = lines.join("\n");
    if trailing {
        s.push('\n');
    }
    s
}

/// 整段替换 `[section]`，段头保留、段内内容换成 `body`。
/// 段不存在就追加。`[apps]` 要增删行，只能整段重写。
fn replace_section(text: &str, section: &str, body: &str) -> String {
    let trailing = text.is_empty() || text.ends_with('\n');
    let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
    let sec_lc = section.to_ascii_lowercase();

    let mut head: Option<usize> = None;
    let mut end: Option<usize> = None;
    for (i, raw) in lines.iter().enumerate() {
        let t = raw.trim();
        if let Some(rest) = t.strip_prefix('[') {
            if let Some(e) = rest.find(']') {
                let name = rest[..e].trim().to_ascii_lowercase();
                if head.is_none() && name == sec_lc {
                    head = Some(i);
                } else if head.is_some() && end.is_none() && name != sec_lc {
                    end = Some(i);
                }
            }
        }
    }

    match head {
        Some(h) => {
            let e = end.unwrap_or(lines.len());
            let mut new_lines: Vec<String> = lines[..=h].to_vec();
            new_lines.extend(body.lines().map(str::to_string));
            // 段与下一个段之间留一个空行，读起来不挤
            if e < lines.len() {
                new_lines.push(String::new());
            }
            new_lines.extend(lines[e..].iter().cloned());
            lines = new_lines;
        }
        None => {
            let mut s = lines.join("\n");
            if !s.is_empty() {
                s.push('\n');
            }
            s.push_str(&format!("\n[{section}]\n{body}"));
            if !trailing {
                return s.trim_end().to_string();
            }
            return s;
        }
    }

    let mut s = lines.join("\n");
    if trailing {
        s.push('\n');
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patch_replaces_existing_key_in_place() {
        let src = "# 我的配置\n[xime]\nlayout = grid\ncols = 3\n";
        let out = patch_key(src, "xime", "cols", "5");
        assert_eq!(out, "# 我的配置\n[xime]\nlayout = grid\ncols = 5\n");
    }

    #[test]
    fn patch_keeps_comments_and_other_sections() {
        let src = "[xime]\ncols = 3\n\n# 下面这段别删\n[apps]\nkonsole = en\n";
        let out = patch_key(src, "xime", "cols", "4");
        assert!(out.contains("# 下面这段别删"), "注释被吃掉了：{out}");
        assert!(out.contains("konsole = en"), "别的段被动了：{out}");
        assert!(out.contains("cols = 4"));
    }

    #[test]
    fn patch_inserts_into_existing_section_without_key() {
        let src = "[xime]\ncols = 3\n\n[apps]\nkonsole = en\n";
        let out = patch_key(src, "xime", "theme", "dark");
        // 必须插在 [xime] 段内，不能跑到 [apps] 后面去
        let theme_pos = out.find("theme = dark").expect("没写进去");
        let apps_pos = out.find("[apps]").expect("不是这个");
        assert!(theme_pos < apps_pos, "插错段了：{out}");
    }

    #[test]
    fn patch_appends_section_when_missing() {
        let src = "[apps]\nkonsole = en\n";
        let out = patch_key(src, "xime", "cols", "7");
        assert!(out.contains("[xime]"), "没建段：{out}");
        assert!(out.contains("cols = 7"));
        assert!(out.contains("[apps]"), "原有段被吃了：{out}");
    }

    #[test]
    fn replace_section_swaps_only_its_body() {
        let src = "[xime]\ncols = 3\n\n[apps]\nkonsole = en\nkate = en\n\n[other]\nx = 1\n";
        let out = replace_section(src, "apps", "workbuddy = zh\n");
        assert!(out.contains("workbuddy = zh"));
        assert!(!out.contains("konsole"), "[apps] 旧内容没清掉：{out}");
        assert!(out.contains("cols = 3"), "[xime] 被动了：{out}");
        assert!(out.contains("[other]"), "[other] 被动了：{out}");
    }

    #[test]
    fn app_table_rejects_bad_rows() {
        assert!(parse_app_table(&[vec!["kon sole".into(), "en".into()]]).is_err());
        assert!(parse_app_table(&[vec!["konsole".into(), "maybe".into()]]).is_err());
        assert!(parse_app_table(&[vec![String::new(), "en".into()]]).is_err());
        // 空行是「刚点了添加还没填」，跳过而不是报错
        assert_eq!(
            parse_app_table(&[vec![String::new(), String::new()]])
                .unwrap()
                .len(),
            0
        );
    }

    #[test]
    fn app_table_normalizes_and_sorts() {
        let rows = vec![
            vec!["WorkBuddy".into(), "中文".into()],
            vec!["kate".into(), "en".into()],
        ];
        let apps = parse_app_table(&rows).unwrap();
        assert_eq!(apps.len(), 2);
        assert_eq!(apps[0].pattern, "kate", "应当按程序名排序");
        assert!(apps[1].chinese);
    }

    #[test]
    fn parse_app_table_deduplicates_pattern_keeping_latest_mode() {
        let rows = vec![
            vec!["Konsole".into(), "en".into()],
            vec!["konsole".into(), "zh".into()],
        ];
        let apps = parse_app_table(&rows).unwrap();
        assert_eq!(apps.len(), 1, "同一程序名不应产生重复规则");
        assert_eq!(apps[0].pattern, "konsole");
        assert!(apps[0].chinese, "后写入的模式应覆盖先写入的");
    }

    #[test]
    fn save_writes_back_removed_apps_against_baseline() {
        let dir =
            std::env::temp_dir().join(format!("xime-save-baseline-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.ini");
        let original = "[apps]\nkonsole = en\n";
        std::fs::write(&path, original).unwrap();

        let mut doc = SettingsDoc::from_text(path.clone(), original);
        doc.set(id::APPS, Value::Table(Vec::new())).unwrap();
        assert!(doc.is_dirty());
        doc.save().unwrap();

        let written = std::fs::read_to_string(&path).unwrap();
        assert!(
            !written.contains("konsole"),
            "删空 [apps] 必须写回 config.ini，实际内容：\n{written}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn temp_doc(tag: &str, original: &str) -> (PathBuf, std::path::PathBuf, SettingsDoc) {
        let dir = std::env::temp_dir().join(format!("xime-model-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.ini");
        std::fs::write(&path, original).unwrap();
        let doc = SettingsDoc::from_text(path.clone(), original);
        (dir, path, doc)
    }

    #[test]
    fn appearance_defaults_and_validation() {
        let doc = SettingsDoc::from_text(PathBuf::from("/tmp/xime-none.ini"), "");
        assert_eq!(doc.get(id::SHOW_HEADER), Some(Value::Bool(true)));
        assert_eq!(doc.get(id::SHOW_SELECTED_BAR), Some(Value::Bool(false)));
        assert_eq!(doc.get(id::SHOW_SHADOW), Some(Value::Bool(true)));
        assert_eq!(doc.get(id::FONT_SIZE), Some(Value::Int(15)));

        let mut doc = doc;
        assert!(doc.set(id::FONT_SIZE, Value::Int(9)).is_err());
        assert!(doc.set(id::FONT_SIZE, Value::Int(29)).is_err());
        assert!(doc
            .set(id::SHOW_HEADER, Value::Text("maybe".into()))
            .is_err());
        assert!(doc.set(id::SHOW_HEADER, Value::Bool(false)).is_ok());
        assert_eq!(doc.get(id::SHOW_HEADER), Some(Value::Bool(false)));
        assert!(doc.set(id::FONT_SIZE, Value::Int(22)).is_ok());
        assert_eq!(doc.get(id::FONT_SIZE), Some(Value::Int(22)));
    }

    #[test]
    fn appearance_options_patch_config_ini_incrementally() {
        let original =
            "# 手写注释\n[xime]\nlayout = horizontal\ntheme = dark\n\n[other]\nkeep = me\n";
        let (dir, path, mut doc) = temp_doc("appearance", original);
        doc.set(id::SHOW_HEADER, Value::Bool(false)).unwrap();
        doc.set(id::SHOW_SELECTED_BAR, Value::Bool(true)).unwrap();
        doc.set(id::SHOW_SHADOW, Value::Bool(false)).unwrap();
        doc.set(id::FONT_SIZE, Value::Int(21)).unwrap();
        assert!(doc.is_dirty());
        doc.save().unwrap();

        let written = std::fs::read_to_string(&path).unwrap();
        assert!(written.contains("# 手写注释"));
        assert!(written.contains("[other]") && written.contains("keep = me"));
        assert!(
            written.contains("theme = dark"),
            "没改主题却被改写了：\n{written}"
        );
        assert!(written.contains("show_header = false"));
        assert!(written.contains("show_selected_bar = true"));
        assert!(written.contains("show_shadow = false"));
        assert!(written.contains("font_size = 21"));
        // 键必须落在 [xime] 段里（不能跑到 [other] 后面）
        let xime = written.split("[xime]").nth(1).unwrap();
        let xime = xime.split("[other]").next().unwrap();
        for k in [
            "show_header",
            "show_selected_bar",
            "show_shadow",
            "font_size",
        ] {
            assert!(xime.contains(k), "{k} 没写进 [xime]：\n{written}");
        }

        // 重新解析应得到同样的生效值
        let again = SettingsDoc::from_text(path.clone(), &written);
        assert_eq!(again.get(id::SHOW_HEADER), Some(Value::Bool(false)));
        assert_eq!(again.get(id::SHOW_SELECTED_BAR), Some(Value::Bool(true)));
        assert_eq!(again.get(id::SHOW_SHADOW), Some(Value::Bool(false)));
        assert_eq!(again.get(id::FONT_SIZE), Some(Value::Int(21)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn external_theme_spec_survives_settings_open_and_save() {
        for spec in ["skin:demo", "fcitx:omarchy"] {
            let original = format!("# 外部皮肤\n[xime]\ntheme = {spec}\n");
            let (dir, path, mut doc) = temp_doc(
                &format!("ext-{}", spec.split(':').next().unwrap()),
                &original,
            );
            assert_eq!(doc.get(id::THEME), Some(Value::Choice(spec.into())));
            assert!(!doc.is_dirty(), "打开设置页不应把外部主题标成已改动");

            // 只改别的项：保存后主题行必须原样保留
            doc.set(id::SHOW_SELECTED_BAR, Value::Bool(true)).unwrap();
            doc.save().unwrap();
            let written = std::fs::read_to_string(&path).unwrap();
            assert!(
                written.contains(&format!("theme = {spec}")),
                "外部主题写法被覆盖了：\n{written}"
            );
            assert!(written.contains("show_selected_bar = true"));
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn switching_theme_rewrites_theme_line_only() {
        let original = "[xime]\ntheme = plasma\nshow_shadow = true\n";
        let (dir, path, mut doc) = temp_doc("theme-switch", original);
        doc.set(id::THEME, Value::Choice("omarchy".into())).unwrap();
        doc.save().unwrap();
        let written = std::fs::read_to_string(&path).unwrap();
        assert!(written.contains("theme = omarchy"));
        assert!(!written.contains("theme = plasma"));
        assert!(written.contains("show_shadow = true"));
        assert!(doc
            .set(id::THEME, Value::Choice("no-such-theme".into()))
            .is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn external_theme_falls_back_to_builtin_when_switched() {
        let original = "[xime]\ntheme = skin:demo\n";
        let (dir, path, mut doc) = temp_doc("theme-fallback", original);
        doc.set(id::THEME, Value::Choice("omarchy".into())).unwrap();
        doc.save().unwrap();
        let written = std::fs::read_to_string(&path).unwrap();
        assert!(
            written.contains("theme = omarchy"),
            "切回内置主题应改写：\n{written}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
