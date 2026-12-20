//! 设置页「程序选择器」的数据层。
//!
//! 只做三件事：扫描 XDG/Flatpak/Snap 的 `.desktop`、把它换算成 `[apps]` 规则真正
//! 匹配的键、提供纯内存搜索。这里不依赖任何 UI 类型，也不引入新 crate。

use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// 匹配键的来源权重。声明顺序即优先级：越小越靠前。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum AppSource {
    CurrentFocus,
    Remembered,
    Desktop,
}

#[derive(Clone, Debug)]
pub(crate) struct AppEntry {
    /// 写入 `[apps]` 的匹配键（已归一化）。
    pub(crate) key: String,
    /// 给用户看的名字（本地化后的 `Name`）。
    pub(crate) display_name: String,
    /// 列表副标题：来源 / 已记住的状态 / 匹配键说明。
    pub(crate) subtitle: String,
    /// 全小写搜索串：英文名、中文名、GenericName、Keywords、key、desktop id。
    pub(crate) search_blob: String,
    pub(crate) source: AppSource,
}

pub(crate) const MAX_PICKER_RESULTS: usize = 20;

#[derive(Clone, Debug)]
pub(crate) struct AppCatalog {
    entries: Vec<AppEntry>,
}

impl AppCatalog {
    /// 真实入口：当前焦点 + 记忆表 + 本机所有 `.desktop`。
    pub(crate) fn load() -> AppCatalog {
        let focus = crate::app_name::remote_pushed()
            .ok()
            .flatten()
            .or_else(crate::app_name::current);
        let remembered = crate::app_mode::entries();
        let xdg_home = std::env::var("XDG_DATA_HOME").ok();
        let xdg_dirs = std::env::var("XDG_DATA_DIRS").ok();
        let home = std::env::var("HOME").ok();
        let dirs = desktop_dirs_from(xdg_home.as_deref(), xdg_dirs.as_deref(), home.as_deref());
        AppCatalog::from_sources(focus, remembered, &dirs, prefer_zh())
    }

    /// 可注入来源的构造入口，供单测使用（不依赖宿主机安装的软件）。
    pub(crate) fn from_sources(
        focus: Option<String>,
        remembered: Vec<(String, bool)>,
        desktop_dirs: &[PathBuf],
        prefer_zh: bool,
    ) -> AppCatalog {
        let mut map: HashMap<String, AppEntry> = HashMap::new();

        if let Some(raw) = focus {
            if let Some(key) = normalize_key(&raw) {
                if !is_xime_self(&key) {
                    upsert(
                        &mut map,
                        AppEntry {
                            key: key.clone(),
                            display_name: raw,
                            subtitle: "当前焦点".into(),
                            search_blob: key.clone(),
                            source: AppSource::CurrentFocus,
                        },
                    );
                }
            }
        }

        for (program, zh) in remembered {
            if let Some(key) = normalize_key(&program) {
                if is_xime_self(&key) {
                    continue;
                }
                let state = if zh { "中文" } else { "英文" };
                upsert(
                    &mut map,
                    AppEntry {
                        key: key.clone(),
                        display_name: key.clone(),
                        subtitle: format!("已记住：{state}"),
                        search_blob: key,
                        source: AppSource::Remembered,
                    },
                );
            }
        }

        for dir in desktop_dirs {
            scan_desktop_dir(dir, 0, prefer_zh, &mut map);
        }

        let mut entries: Vec<AppEntry> = map.into_values().collect();
        entries.sort_by(|a, b| {
            a.source
                .cmp(&b.source)
                .then_with(|| {
                    a.display_name
                        .to_lowercase()
                        .cmp(&b.display_name.to_lowercase())
                })
                .then_with(|| a.key.cmp(&b.key))
        });
        AppCatalog { entries }
    }

    /// 纯内存搜索。返回 `(最多 limit 条, 是否还有更多)`。
    pub(crate) fn search(&self, query: &str, limit: usize) -> (Vec<&AppEntry>, bool) {
        let q = query.trim().to_lowercase();
        let mut ranked: Vec<(u8, &AppEntry)> = Vec::new();

        if q.is_empty() {
            ranked.extend(self.entries.iter().map(|e| (0, e)));
        } else {
            let terms: Vec<&str> = q.split_whitespace().collect();
            for e in &self.entries {
                if !terms.iter().all(|t| e.search_blob.contains(t)) {
                    continue;
                }
                let name_lc = e.display_name.to_lowercase();
                let rank = if e.key == q {
                    0
                } else if e.key.starts_with(&q) {
                    1
                } else if name_lc.starts_with(&q) {
                    2
                } else if e.key.contains(&q) {
                    3
                } else if name_lc.contains(&q) {
                    4
                } else {
                    5
                };
                ranked.push((rank, e));
            }
        }

        ranked.sort_by(|(ra, a), (rb, b)| {
            ra.cmp(rb)
                .then_with(|| a.source.cmp(&b.source))
                .then_with(|| a.key.len().cmp(&b.key.len()))
                .then_with(|| a.key.cmp(&b.key))
        });
        let truncated = ranked.len() > limit;
        ranked.truncate(limit);
        (ranked.into_iter().map(|(_, e)| e).collect(), truncated)
    }
}

fn upsert(map: &mut HashMap<String, AppEntry>, entry: AppEntry) {
    match map.get_mut(&entry.key) {
        None => {
            map.insert(entry.key.clone(), entry);
        }
        Some(existing) => {
            // 高优先级来源（焦点/记忆）覆盖低优先级；但仍继承桌面条目的
            // 友好显示名与更丰富的搜索串，这样「已记住的 konsole」也能用
            // 中文名「终端」搜到。
            if entry.source < existing.source {
                let desktop_name = if existing.display_name != existing.key {
                    Some(existing.display_name.clone())
                } else {
                    None
                };
                let mut merged = entry;
                if merged.display_name == merged.key {
                    if let Some(name) = desktop_name {
                        merged.display_name = name;
                    }
                }
                merged.search_blob = format!("{} {}", merged.search_blob, existing.search_blob);
                *existing = merged;
            } else {
                if existing.display_name == existing.key && entry.display_name != entry.key {
                    existing.display_name = entry.display_name;
                }
                existing.search_blob = format!("{} {}", existing.search_blob, entry.search_blob);
            }
        }
    }
}

fn scan_desktop_dir(
    dir: &Path,
    depth: usize,
    prefer_zh: bool,
    map: &mut HashMap<String, AppEntry>,
) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for ent in rd.flatten() {
        let path = ent.path();
        let Ok(ft) = ent.file_type() else { continue };
        // 不跟随目录符号链接，避免环。
        if ft.is_dir() {
            if depth < 1 {
                scan_desktop_dir(&path, depth + 1, prefer_zh, map);
            }
            continue;
        }
        let is_file = if ft.is_symlink() {
            std::fs::metadata(&path)
                .map(|m| m.is_file())
                .unwrap_or(false)
        } else {
            ft.is_file()
        };
        if !is_file {
            continue;
        }
        if path.extension().and_then(|e| e.to_str()) != Some("desktop") {
            continue;
        }
        let Some(id) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        if id.is_empty() || id == ".desktop" {
            continue;
        }
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        let content = String::from_utf8_lossy(&bytes);
        if let Some(entry) = parse_desktop_str(id, &content, prefer_zh) {
            upsert(map, entry);
        }
    }
}

/// 解析单个 `.desktop` 文件。只读 `[Desktop Entry]` 段。
pub(crate) fn parse_desktop_str(
    desktop_id: &str,
    content: &str,
    prefer_zh: bool,
) -> Option<AppEntry> {
    let mut in_entry = false;
    let mut started = false;
    let mut kv: HashMap<&str, &str> = HashMap::new();

    for line in content.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            if line == "[Desktop Entry]" {
                in_entry = true;
                started = true;
                continue;
            }
            if started {
                // [Desktop Action ...] 里也有 Name/Exec，读到就停。
                break;
            }
            continue;
        }
        if !in_entry {
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            kv.insert(k.trim(), v.trim());
        }
    }

    if kv.get("Type").copied() != Some("Application") {
        return None;
    }
    if bool_true(kv.get("Hidden")) || bool_true(kv.get("NoDisplay")) {
        return None;
    }

    let key = kv
        .get("StartupWMClass")
        .and_then(|v| normalize_key(v))
        .or_else(|| kv.get("Exec").and_then(|v| extract_exec_key(v)))
        .or_else(|| normalize_desktop_id(desktop_id))?;

    if is_xime_self(&key) || key.contains(char::is_whitespace) {
        return None;
    }

    let display_name = if prefer_zh {
        kv.get("Name[zh_CN]")
            .or_else(|| kv.get("Name[zh_Hans]"))
            .or_else(|| kv.get("Name[zh]"))
            .or_else(|| kv.get("Name"))
            .copied()
            .unwrap_or(&key)
    } else {
        kv.get("Name").copied().unwrap_or(&key)
    }
    .to_string();

    let mut blob = vec![
        key.to_lowercase(),
        desktop_id.to_lowercase(),
        display_name.to_lowercase(),
    ];
    for k in [
        "Name",
        "Name[zh_CN]",
        "Name[zh_Hans]",
        "Name[zh]",
        "GenericName",
        "GenericName[zh_CN]",
        "GenericName[zh]",
        "Keywords",
        "Keywords[zh_CN]",
        "Exec",
    ] {
        if let Some(v) = kv.get(k) {
            blob.push(v.to_lowercase());
        }
    }

    Some(AppEntry {
        key: key.clone(),
        display_name,
        subtitle: key,
        search_blob: blob.join(" "),
        source: AppSource::Desktop,
    })
}

fn bool_true(v: Option<&&str>) -> bool {
    v.is_some_and(|s| s.eq_ignore_ascii_case("true"))
}

/// `StartupWMClass` / `Exec` / desktop id 统一走这里。
pub(crate) fn normalize_key(raw: &str) -> Option<String> {
    let key = crate::app_mode::normalize(raw);
    if key.is_empty() || key.contains(char::is_whitespace) {
        None
    } else {
        Some(key)
    }
}

fn is_xime_self(key: &str) -> bool {
    matches!(key, "xime" | "xime-settings")
}

/// 从 `Exec=` 行推导真实可执行程序名。
pub(crate) fn extract_exec_key(exec: &str) -> Option<String> {
    let words = split_exec(exec);
    let mut i = 0usize;

    loop {
        let word = words.get(i)?.as_str();
        // Exec 里写绝对路径很常见（/usr/bin/flatpak、/bin/sh），按 basename 匹配。
        let cmd = word.rsplit('/').next().unwrap_or(word);
        match cmd {
            "env" => {
                i += 1;
                while let Some(w) = words.get(i) {
                    if w.starts_with('-') || w.contains('=') {
                        i += 1;
                    } else {
                        break;
                    }
                }
            }
            "pkexec" | "sudo" | "doas" => {
                i += 1;
                while let Some(w) = words.get(i) {
                    if matches!(
                        w.as_str(),
                        "-u" | "-g" | "-h" | "-p" | "-C" | "-r" | "-t" | "--user" | "--group"
                    ) {
                        i += 2;
                    } else if w.starts_with('-') {
                        i += 1;
                    } else {
                        break;
                    }
                }
            }
            "gamemoderun" | "prime-run" | "mangohud" | "firejail" | "bwrap" | "dbus-launch" => {
                i += 1;
                while let Some(w) = words.get(i) {
                    if w.starts_with('-') {
                        i += 1;
                    } else {
                        break;
                    }
                }
            }
            "flatpak" | "snap" => {
                i += 1;
                if words.get(i).map(String::as_str) != Some("run") {
                    return None;
                }
                i += 1;
                while let Some(w) = words.get(i) {
                    if w.starts_with('-') {
                        i += 1;
                    } else {
                        return normalize_exec_basename(w);
                    }
                }
                return None;
            }
            // 这些命令的真实目标在参数里，无法可靠推导。
            "sh" | "bash" | "zsh" | "dash" | "xdg-open" | "gio" | "kde-open" | "kioclient"
            | "kioclient5" => return None,
            w if w.starts_with('%') => {
                // 字段代码不可能是命令
                return None;
            }
            _ => return normalize_exec_basename(word),
        }
    }
}

fn normalize_exec_basename(word: &str) -> Option<String> {
    let base = word.rsplit('/').next().unwrap_or(word);
    if base.is_empty() {
        return None;
    }
    let lower = base.to_ascii_lowercase();
    let stripped = [".appimage", ".sh", ".py", ".bin", ".exe"]
        .iter()
        .find_map(|suffix| {
            lower
                .strip_suffix(*suffix)
                .map(|_| &base[..base.len() - suffix.len()])
        })
        .unwrap_or(base);
    normalize_key(stripped)
}

fn normalize_desktop_id(desktop_id: &str) -> Option<String> {
    let mut id = desktop_id.strip_suffix(".desktop").unwrap_or(desktop_id);
    // Telegram/Electron 会把随机哈希拼在 desktop id 里：
    // org.telegram.desktop._<hex>.desktop → 去哈希后还剩一个中间的 .desktop。
    if let Some(pos) = id.rfind("._") {
        let tail = &id[pos + 2..];
        if tail.len() >= 16 && tail.chars().all(|c| c.is_ascii_hexdigit()) {
            id = &id[..pos];
        }
    }
    if let Some(stripped) = id.strip_suffix(".desktop") {
        id = stripped;
    }
    if id.is_empty() || id.starts_with('.') {
        return None;
    }
    normalize_key(id)
}

fn split_exec(exec: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut chars = exec.chars();

    while let Some(c) = chars.next() {
        match quote {
            Some(q) => {
                if c == q {
                    quote = None;
                } else if c == '\\' {
                    if let Some(n) = chars.next() {
                        cur.push(n);
                    }
                } else {
                    cur.push(c);
                }
            }
            None => match c {
                '\'' | '"' => quote = Some(c),
                '\\' => {
                    if let Some(n) = chars.next() {
                        cur.push(n);
                    }
                }
                c if c.is_whitespace() => {
                    if !cur.is_empty() {
                        out.push(std::mem::take(&mut cur));
                    }
                }
                _ => cur.push(c),
            },
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

pub(crate) fn prefer_zh() -> bool {
    ["LC_ALL", "LC_MESSAGES", "LANG"]
        .iter()
        .filter_map(|k| std::env::var(k).ok())
        .any(|v| v.to_lowercase().contains("zh"))
}

/// 目录发现。抽成纯函数便于单测（不读真实环境）。
pub(crate) fn desktop_dirs_from(
    xdg_data_home: Option<&str>,
    xdg_data_dirs: Option<&str>,
    home: Option<&str>,
) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let mut push = |p: PathBuf| {
        if !dirs.contains(&p) {
            dirs.push(p);
        }
    };

    if let Some(h) = xdg_data_home.filter(|s| !s.is_empty()) {
        push(Path::new(h).join("applications"));
    } else if let Some(h) = home.filter(|s| !s.is_empty()) {
        push(Path::new(h).join(".local/share/applications"));
    }

    let data_dirs: Vec<&str> = match xdg_data_dirs.filter(|s| !s.is_empty()) {
        Some(v) => v.split(':').filter(|s| !s.is_empty()).collect(),
        None => vec!["/usr/local/share", "/usr/share"],
    };
    for d in data_dirs {
        push(Path::new(d).join("applications"));
    }

    if let Some(h) = home.filter(|s| !s.is_empty()) {
        push(Path::new(h).join(".local/share/flatpak/exports/share/applications"));
    }
    push(PathBuf::from("/var/lib/flatpak/exports/share/applications"));
    push(PathBuf::from("/var/lib/snapd/desktop/applications"));
    dirs
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(key: &str) -> AppEntry {
        AppEntry {
            key: key.into(),
            display_name: key.into(),
            subtitle: key.into(),
            search_blob: key.to_lowercase(),
            source: AppSource::Desktop,
        }
    }

    fn tmp_dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("xime-apps-test-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn write_desktop(dir: &Path, name: &str, body: &str) {
        std::fs::write(dir.join(name), body).unwrap();
    }

    #[test]
    fn startup_wm_class_wins_over_exec_and_id() {
        let e = parse_desktop_str(
            "org.example.Wrong.desktop",
            "[Desktop Entry]\nType=Application\nName=Konsole\nStartupWMClass=Konsole\nExec=/usr/bin/other\n",
            false,
        )
        .unwrap();
        assert_eq!(e.key, "konsole");
    }

    #[test]
    fn exec_strips_env_pkexec_quotes_and_field_codes() {
        assert_eq!(
            extract_exec_key("env DESKTOPINTEGRATION=1 pkexec /usr/bin/ksystemlog %U"),
            Some("ksystemlog".into())
        );
        assert_eq!(
            extract_exec_key("\"/opt/My App/my-app\" --open %F"),
            Some("my-app".into())
        );
    }

    #[test]
    fn exec_strips_appimage_and_sh_suffix_before_normalize() {
        assert_eq!(
            extract_exec_key("/opt/cherry_studio.appimage --no-sandbox"),
            Some("cherry_studio".into())
        );
        assert_eq!(extract_exec_key("pycharm.sh"), Some("pycharm".into()));
    }

    #[test]
    fn exec_extracts_flatpak_and_snap_app_id() {
        assert_eq!(
            extract_exec_key("/usr/bin/flatpak run --branch=stable com.spotify.Client %U"),
            Some("client".into())
        );
        assert_eq!(extract_exec_key("snap run firefox"), Some("firefox".into()));
    }

    #[test]
    fn exec_shell_wrapper_falls_back_to_desktop_id() {
        let e = parse_desktop_str(
            "org.example.Foo.desktop",
            "[Desktop Entry]\nType=Application\nName=Foo\nExec=sh -c \"echo hi\"\n",
            false,
        )
        .unwrap();
        assert_eq!(e.key, "foo");
    }

    #[test]
    fn desktop_parser_ignores_desktop_action_section() {
        let e = parse_desktop_str(
            "dev.zed.Zed.desktop",
            "[Desktop Entry]\nType=Application\nName=Zed\nExec=zed-editor\n\n[Desktop Action NewWorkspace]\nName=Open a new workspace\nExec=zed-editor --new\n",
            false,
        )
        .unwrap();
        assert_eq!(e.display_name, "Zed");
    }

    #[test]
    fn desktop_parser_skips_hidden_nodisplay_and_non_application() {
        assert!(parse_desktop_str(
            "a.desktop",
            "[Desktop Entry]\nType=Application\nName=A\nHidden=true\nExec=a\n",
            false
        )
        .is_none());
        assert!(parse_desktop_str(
            "b.desktop",
            "[Desktop Entry]\nType=Application\nName=B\nNoDisplay=true\nExec=b\n",
            false
        )
        .is_none());
        assert!(parse_desktop_str(
            "c.desktop",
            "[Desktop Entry]\nType=Link\nName=C\nExec=c\n",
            false
        )
        .is_none());
    }

    #[test]
    fn desktop_parser_prefers_zh_cn_name_and_keeps_english_in_search_blob() {
        let e = parse_desktop_str(
            "org.kde.konsole.desktop",
            "[Desktop Entry]\nType=Application\nName=Konsole\nName[zh_CN]=终端\nGenericName=Terminal\nExec=konsole\n",
            true,
        )
        .unwrap();
        assert_eq!(e.display_name, "终端");
        assert!(e.search_blob.contains("konsole"));
        assert!(e.search_blob.contains("terminal"));
    }

    #[test]
    fn desktop_id_strips_telegram_hash_suffix() {
        assert_eq!(
            normalize_desktop_id("org.telegram.desktop._87a060d977c35c495d2bd98c2d47db86.desktop"),
            Some("telegram".into())
        );
    }

    #[test]
    fn catalog_merges_focus_remembered_and_desktop_without_duplicates() {
        let d = tmp_dir("merge");
        write_desktop(
            &d,
            "org.kde.konsole.desktop",
            "[Desktop Entry]\nType=Application\nName=Konsole\nName[zh_CN]=终端\nExec=konsole\n",
        );
        write_desktop(
            &d,
            "firefox.desktop",
            "[Desktop Entry]\nType=Application\nName=Firefox\nExec=firefox\n",
        );

        let cat = AppCatalog::from_sources(
            Some("konsole".into()),
            vec![("konsole".into(), false)],
            std::slice::from_ref(&d),
            true,
        );
        assert_eq!(
            cat.entries.iter().filter(|e| e.key == "konsole").count(),
            1,
            "同一程序不应重复出现"
        );
        let konsole = cat.entries.iter().find(|e| e.key == "konsole").unwrap();
        assert_eq!(konsole.source, AppSource::CurrentFocus);
        assert_eq!(konsole.display_name, "终端", "应继承桌面条目的中文名");
        assert!(cat.entries.iter().any(|e| e.key == "firefox"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn catalog_filters_out_xime_settings_from_focus() {
        let cat = AppCatalog::from_sources(Some("xime-settings".into()), Vec::new(), &[], false);
        assert!(cat.entries.is_empty());
    }

    #[test]
    fn catalog_skips_empty_stem_dot_desktop_file() {
        let d = tmp_dir("empty-stem");
        write_desktop(
            &d,
            ".desktop",
            "[Desktop Entry]\nType=Application\nName=Bad\nExec=bad\n",
        );
        let cat = AppCatalog::from_sources(None, Vec::new(), std::slice::from_ref(&d), false);
        assert!(cat.entries.is_empty());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn catalog_search_ranks_exact_key_before_prefix_and_blob() {
        let cat = AppCatalog {
            entries: vec![entry("code"), entry("code-insiders"), entry("vscode")],
        };
        let (hits, _) = cat.search("code", MAX_PICKER_RESULTS);
        assert_eq!(hits[0].key, "code");
        assert_eq!(hits[1].key, "code-insiders");
    }

    #[test]
    fn catalog_search_respects_limit_and_reports_truncation() {
        let entries = (0..25).map(|i| entry(&format!("app{i:02}"))).collect();
        let cat = AppCatalog { entries };
        let (hits, truncated) = cat.search("app", 20);
        assert_eq!(hits.len(), 20);
        assert!(truncated);
    }
}
