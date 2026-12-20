//! 按应用记住中英状态。
//!
//! 用户在不同应用里的输入习惯往往不同：终端里想默认英文，聊天软件里想默认中文。
//! `[apps]` 规则给出**首次**的默认值，而用户在某应用里手动切过之后，这里记下
//! 结果，下次聚焦该应用就恢复上次的状态——比每次回到配置默认更贴合实际。
//!
//! 存哪：`$XDG_STATE_HOME/xime/app-modes.tsv`（默认 `~/.local/state/xime/`）。
//! 不放 config（那是用户手写的），也不放 runtime（跨会话要保留）。
//!
//! 为什么是「整表读改写」而不用追加写：这份表是「每个程序一行」的键值快照，
//! 与上屏历史不同，它不会随使用增长。多个前端进程同时写的机会极小（只有
//! DBus 前端有 program 名），但仍用「临时文件 + rename」保证原子，避免读到半截。
//!
//! 格式：`程序名 \t zh|en`，一行一个。程序名统一小写、只存 basename。

use std::collections::HashMap;
use std::path::PathBuf;

fn base_dir() -> Option<PathBuf> {
    if let Some(d) = std::env::var_os("XDG_STATE_HOME") {
        if !d.is_empty() {
            return Some(PathBuf::from(d).join("xime"));
        }
    }
    std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state/xime"))
}

pub fn path() -> Option<PathBuf> {
    base_dir().map(|d| d.join("app-modes.tsv"))
}

/// 记忆表的指纹：mtime 纳秒 + inode + 大小；不存在时用固定哨兵。
///
/// 已打开的 DBus `InputContext` 用它判断 `xime --clear-app-modes` 是否发生，
/// 从而在下次按键/聚焦时回退到 `[apps]` 规则。
pub fn stamp() -> u64 {
    match path() {
        Some(p) => stamp_path(&p),
        None => 0,
    }
}

fn stamp_path(p: &std::path::Path) -> u64 {
    const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;
    let mut h = FNV_OFFSET;
    let mut mix = |v: u64| {
        h ^= v;
        h = h.wrapping_mul(FNV_PRIME);
    };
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
            mix(0x9e37_79b9_7f4a_7c15);
            mix(0);
        }
    }
    h
}

/// WPS Office 各组件报上来的名字不统一：KWin 的 `resourceClass` 是 `wpsoffice`，
/// 桌面文件里 Writer 是 `wps`、表格是 `et`、演示是 `wpp`、PDF 是 `wpspdf`。
/// 全部收敛到 `wps`，让用户写一条 `wps = zh` 就能覆盖整套办公套件。
pub fn canonical_app(name: &str) -> &str {
    match name {
        "wpsoffice" | "wps-office" | "wpspdf" | "et" | "wpp" => "wps",
        other => other,
    }
}

/// `[apps]` 规则键用同一套别名；末尾的 `*` 保留（前缀匹配仍可用 `wps*`）。
pub fn canonical_pattern(raw: &str) -> String {
    let s = raw.trim().to_ascii_lowercase();
    match s.strip_suffix('*') {
        Some(prefix) => format!("{}*", canonical_app(prefix.trim())),
        None => canonical_app(&s).to_string(),
    }
}

/// 把应用名规整成 `[apps]` 规则的匹配键，也让日志统一好读。
///
/// 四种来源给的形态不一样：KWin 的 `resourceClass` 是 `konsole`；GNOME 的
/// `get_gtk_application_id()` 可能是 `org.gnome.Nautilus`；Hyprland 的 `class`
/// 是 `kitty`；X11 的 `WM_CLASS` 是 `xterm\0XTerm\0`。统一成：
/// 取 basename → 去 `.desktop` 后缀 → 取反向域名的最后一段 → 转小写 → 收敛别名。
///
/// `org.gnome.Nautilus` → `nautilus`，`/usr/bin/Konsole` → `konsole`，
/// `code-insiders` → `code-insiders`（没有点，原样保留），
/// `wpsoffice` → `wps`（与 `[apps] wps` 规则对齐）。
pub fn normalize(raw: &str) -> String {
    let base = raw.rsplit('/').next().unwrap_or(raw).trim();
    let base = base.strip_suffix(".desktop").unwrap_or(base);
    // 反向域名只取最后一段：org.gnome.Nautilus -> Nautilus
    let tail = match base.rsplit_once('.') {
        Some((head, tail)) if !head.is_empty() && !tail.is_empty() => tail,
        _ => base,
    };
    canonical_app(&tail.to_ascii_lowercase()).to_string()
}

/// 把程序名规整成存储键。与 `[apps]` 规则匹配共用 `normalize`，
/// 保证「同一应用在不同桌面/不同前端上报的形态不同」不会存成两条记忆。
fn key(program: &str) -> String {
    normalize(program)
}

/// 读整表。文件不存在 / 解析失败都当作空表——记忆是锦上添花，读不到就退回默认。
fn load_from(p: &std::path::Path) -> HashMap<String, bool> {
    let Ok(text) = std::fs::read_to_string(p) else {
        return HashMap::new();
    };
    let mut m = HashMap::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some((k, v)) = line.split_once('\t') {
            let k = key(k);
            if k.is_empty() {
                continue;
            }
            match v.trim() {
                "zh" => {
                    m.insert(k, true);
                }
                "en" => {
                    m.insert(k, false);
                }
                _ => {}
            }
        }
    }
    m
}

fn load_map() -> HashMap<String, bool> {
    path().map(|p| load_from(&p)).unwrap_or_default()
}

/// 把整表原子写回：临时文件 + rename，避免并发写时读到半截。
fn save_to(p: &std::path::Path, m: &HashMap<String, bool>) {
    if let Some(dir) = p.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    // 稳定顺序，便于人工查看 / diff
    let mut rows: Vec<(&String, &bool)> = m.iter().collect();
    rows.sort_by(|a, b| a.0.cmp(b.0));
    let mut body = String::new();
    for (prog, zh) in rows {
        body.push_str(prog);
        body.push('\t');
        body.push_str(if *zh { "zh" } else { "en" });
        body.push('\n');
    }
    let tmp = p.with_extension("tmp");
    if std::fs::write(&tmp, body).is_ok() {
        let _ = std::fs::rename(&tmp, p);
    }
}

/// 查某个程序上次记住的状态。`None` 表示没记过，调用方应回退到 `[apps]` 规则或全局。
pub fn get(program: &str) -> Option<bool> {
    let k = key(program);
    if k.is_empty() {
        return None;
    }
    load_map().get(&k).copied()
}

/// 记住某个程序的中英状态。写失败静默忽略：这只影响下次默认值，不该打断输入。
pub fn set(program: &str, chinese: bool) {
    let k = key(program);
    if k.is_empty() {
        return;
    }
    let Some(p) = path() else {
        return;
    };
    let mut m = load_from(&p);
    if m.get(&k) == Some(&chinese) {
        return; // 没变化，不碰磁盘
    }
    m.insert(k, chinese);
    save_to(&p, &m);
}

/// 列出全部记忆（程序名, 是否中文），按程序名排序。供 `--app-modes` 展示与排查。
pub fn entries() -> Vec<(String, bool)> {
    let mut v: Vec<(String, bool)> = load_map().into_iter().collect();
    v.sort_by(|a, b| a.0.cmp(&b.0));
    v
}

/// 清空全部记忆（账号/偏好重置时用）。
pub fn clear() {
    if let Some(p) = path() {
        let _ = std::fs::remove_file(p);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_normalizes_basename_and_case() {
        assert_eq!(key("/usr/bin/Konsole"), "konsole");
        assert_eq!(key("WorkBuddy"), "workbuddy");
        assert_eq!(key("  code  "), "code");
        assert_eq!(key(""), "");
    }

    #[test]
    fn wps_aliases_share_one_key() {
        // KWin 的 resourceClass、桌面文件的 StartupWMClass、各组件可执行名都不一样，
        // 但必须落到同一个键，否则 [apps] wps = zh 在 WPS 里永远不生效。
        for raw in [
            "wps",
            "WPS",
            "wpsoffice",
            "/usr/bin/wps",
            "wps-office",
            "wpspdf",
            "et",
            "wpp",
        ] {
            assert_eq!(key(raw), "wps", "{raw} 应收敛到 wps");
        }
        assert_eq!(key("/usr/bin/konsole"), "konsole", "非 WPS 应用不受影响");
        assert_eq!(canonical_pattern("WPSOffice"), "wps");
        assert_eq!(canonical_pattern("wps*"), "wps*");
    }

    #[test]
    fn set_get_roundtrip() {
        // 直接用临时路径测内部函数，避免动全局 XDG_STATE_HOME 与其它测试抢
        let dir = std::env::temp_dir().join(format!("xime-appmode-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let p = dir.join("app-modes.tsv");

        assert_eq!(load_from(&p).get("konsole"), None);
        let mut m = load_from(&p);
        m.insert(key("konsole"), false);
        save_to(&p, &m);
        assert_eq!(load_from(&p).get("konsole"), Some(&false));

        // 同一程序不同写法落到同一个 key
        let mut m = load_from(&p);
        m.insert(key("/usr/bin/Konsole"), true);
        save_to(&p, &m);
        let back = load_from(&p);
        assert_eq!(back.get("konsole"), Some(&true));
        assert_eq!(back.len(), 1, "大小写/路径应归一成同一条");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
