//! 设置页。
//!
//! # 分层的理由
//!
//! ```text
//!   schema.rs   声明有哪些项（const 数据，无 UI 类型）
//!      ↓
//!   model.rs    唯一真相：读 config.ini、校验、增量写回
//!      ↓
//!   form.rs     FormModel：UI 无关的表单快照 + Action
//!      ↓
//!   view.rs     View / Controller 两个 trait ← 换 UI 框架只动这以下
//!      ↓
//!   view_slint.rs / 将来的 gtk.rs、qt.rs、web.rs
//! ```
//!
//! 判断标准很简单：**新写一个后端时，上面四层能不能一行不改**。
//! 文本后端 `PrintView` 就是拿来做这件事的验证——它只有几十行，
//! 却能完整跑通「读设置 → 生成表单 → 渲染」，说明中间表示是够用的。
//!
//! # 为什么不做真原生
//!
//! GTK4/libadwaita、Qt/Kirigami、DTK 三套工具包互斥，且都要系统 dev 库，
//! 与「musl 静态链接、零动态依赖、单文件分发」直接冲突。而这四个桌面都
//! **不接受第三方把设置页嵌进系统设置**（GNOME 没有该机制、KDE 的 KCM
//! 只给自家模块、deepin 控制中心同理），真实惯例本来就是独立窗口。
//! 所以「原生」的落点是控件的度量与配色，不是宿主集成——见 `theme.rs`。

pub(crate) mod apps;
pub mod form;
pub mod model;
pub mod schema;
pub mod theme;
pub mod view;
pub mod view_slint;
pub mod window;

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use form::{Action, Diag, FormModel, Status};
use model::SettingsDoc;
use theme::Tokens;
use view::{Controller, View};

/// 打开方式。命令行入口在这里分派，UI 后端不关心自己被谁叫起来。
pub enum Mode {
    /// 图形界面
    Gui,
    /// 打印当前设置（无 GUI 环境、脚本、排障都用这个）
    Print,
    /// 打印当前桌面算出来的主题令牌
    PrintTheme,
    /// 命令行改一项：`id=value`，可重复
    Set(Vec<(String, String)>),
}

pub fn run(mode: Mode) -> Result<(), String> {
    match mode {
        Mode::Gui => {
            let mut app = App::new();
            let mut view = view_slint::SlintView::new();
            view.run(&mut app)
        }
        Mode::Print => {
            let mut app = App::new();
            let mut view = PrintView;
            view.run(&mut app)
        }
        Mode::PrintTheme => {
            print_theme(&Tokens::detect());
            Ok(())
        }
        Mode::Set(pairs) => set_from_cli(pairs),
    }
}

/// 设置面板的控制器：持有文档、当前快照、诊断值与主题令牌。
pub struct App {
    doc: SettingsDoc,
    model: FormModel,
    diag: Diag,
    tokens: Tokens,
}

impl App {
    pub fn new() -> App {
        App::with_doc(SettingsDoc::load())
    }

    /// 用指定文档建控制器。图形入口用 `new()`；测试要指向临时文件，
    /// 所以把「读哪里」这一步拆出来。
    pub(crate) fn with_doc(doc: SettingsDoc) -> App {
        let diag = collect_diag(&doc);
        let mut model = FormModel::build(&doc, &diag);
        model.refresh_visibility();
        App {
            tokens: Tokens::detect(),
            doc,
            model,
            diag,
        }
    }

    /// 重建快照，并带上一句状态提示。
    ///
    /// 每次改值都整份重建而不是局部改一个字段：表单总共十几项，
    /// 重建的开销可以忽略，但局部更新很容易漏掉 `depends_on` 的可见性重算。
    fn refresh(&mut self, status: Option<Status>) {
        self.diag = collect_diag(&self.doc);
        self.model = FormModel::build(&self.doc, &self.diag);
        self.model.refresh_visibility();
        self.model.status = status;
    }

    fn switch_im(&self, target: &str) -> (String, bool) {
        let Some(sw) = find_xime_switch() else {
            return ("未找到 xime-switch，无法切换输入法".to_string(), false);
        };
        let out = match Command::new(&sw).arg(target).stdin(Stdio::null()).output() {
            Ok(o) => o,
            Err(e) => return (format!("执行 {} {target} 失败：{e}", sw.display()), false),
        };
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        if out.status.success() {
            let last = stdout.lines().rev().map(str::trim).find(|l| !l.is_empty());
            let text = match last {
                Some(line) => format!("已切换到 {target}：{line}"),
                None => format!("已切换到 {target}"),
            };
            (text, true)
        } else {
            let detail = stderr
                .lines()
                .rev()
                .chain(stdout.lines().rev())
                .map(str::trim)
                .find(|l| !l.is_empty())
                .unwrap_or("未知错误");
            (format!("切换到 {target} 失败：{detail}"), false)
        }
    }
}

impl Controller for App {
    fn model(&self) -> &FormModel {
        &self.model
    }

    fn tokens(&self) -> &Tokens {
        &self.tokens
    }

    fn apply(&mut self, action: Action) -> Result<(), String> {
        match action {
            Action::Set { id, value } => {
                let r = self.doc.set(&id, value);
                let status = match &r {
                    Ok(()) => Status {
                        text: "已修改，还没保存".into(),
                        ok: true,
                    },
                    Err(e) => Status {
                        text: e.clone(),
                        ok: false,
                    },
                };
                self.refresh(Some(status));
                r
            }
            Action::Run { id } => {
                let (text, ok) = match id.as_str() {
                    "action.clear-app-modes" => {
                        crate::app_mode::clear();
                        ("已清空记住的状态".to_string(), true)
                    }
                    "action.switch-xime" => self.switch_im("xime"),
                    "action.switch-fcitx5" => self.switch_im("fcitx5"),
                    other => (format!("未知操作：{other}"), false),
                };
                self.refresh(Some(Status { text, ok }));
                if ok {
                    Ok(())
                } else {
                    Err("未知操作".into())
                }
            }
        }
    }

    fn save(&mut self) -> Result<PathBuf, String> {
        let r = self.doc.save();
        if r.is_ok() {
            // 运行中的 xime 立即重载，无需等 400ms 节流窗口。
            crate::fcitx_dbus::notify_reload_config();
        }
        match &r {
            Ok(p) => self.refresh(Some(Status {
                text: format!("已保存到 {}", p.display()),
                ok: true,
            })),
            Err(e) => self.refresh(Some(Status {
                text: e.clone(),
                ok: false,
            })),
        }
        r
    }

    fn revert(&mut self) {
        self.doc.revert();
        self.refresh(Some(Status {
            text: "已丢弃改动".into(),
            ok: true,
        }));
    }

    fn is_dirty(&self) -> bool {
        self.doc.is_dirty()
    }
}

fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path)
        .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

/// 找 `xime-switch`：优先与当前可执行文件同目录（解包装/开发态），
/// 再查系统目录与 PATH。
fn find_xime_switch() -> Option<PathBuf> {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let p = dir.join("xime-switch");
            if is_executable(&p) {
                return Some(p);
            }
        }
    }
    for p in ["/usr/bin/xime-switch", "/usr/local/bin/xime-switch"] {
        let p = PathBuf::from(p);
        if is_executable(&p) {
            return Some(p);
        }
    }
    if let Ok(path) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path) {
            let p = dir.join("xime-switch");
            if is_executable(&p) {
                return Some(p);
            }
        }
    }
    None
}

fn command_output(prog: &str, args: &[&str]) -> Option<String> {
    let out = Command::new(prog)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .ok()?;
    if out.status.success() {
        Some(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        None
    }
}

/// 从 `busctl --user list` 文本里取 `org.freedesktop.IBus` 的持有者进程名。
/// PID 列为 `-` 的 activatable 服务不算持有者。
fn gnome_ibus_owner_from_busctl(text: &str) -> Option<String> {
    for line in text.lines() {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() >= 3 && cols[0] == "org.freedesktop.IBus" && cols[1] != "-" {
            return Some(cols[2].to_string());
        }
    }
    None
}

fn process_running(name: &str) -> bool {
    Command::new("pgrep")
        .args(["-x", name])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn detect_gnome_active_im(busctl_output: &str) -> String {
    match gnome_ibus_owner_from_busctl(busctl_output).as_deref() {
        Some("ibus-daemon") => {
            let engine = command_output("ibus", &["engine"]).unwrap_or_default();
            if engine.to_ascii_lowercase().contains("xime") {
                "xime（IBus）".to_string()
            } else {
                "IBus（未选 xime）".to_string()
            }
        }
        Some("fcitx5") => "fcitx5".to_string(),
        Some(other) => other.to_string(),
        None => "未检测到运行中的输入法".to_string(),
    }
}

/// 检测当前输入法：GNOME 看 org.freedesktop.IBus 持有者/当前引擎；
/// KDE / wlroots / 其他看运行中的 xime / fcitx5 进程。
pub(crate) fn detect_active_im() -> String {
    let base = match theme::Desk::detect() {
        theme::Desk::Gnome => {
            let busctl = command_output("busctl", &["--user", "list"]).unwrap_or_default();
            detect_gnome_active_im(&busctl)
        }
        _ => match (process_running("xime"), process_running("fcitx5")) {
            (true, true) => "xime + fcitx5".to_string(),
            (true, false) => "xime".to_string(),
            (false, true) => "fcitx5".to_string(),
            (false, false) => "未检测到运行中的输入法".to_string(),
        },
    };
    let fcitx = if crate::ibus::fcitx5_installed() {
        "已安装"
    } else {
        "未安装"
    };
    format!("{base}；fcitx5 {fcitx}")
}

/// 采集诊断值。这些是运行时状态（版本、焦点应用、组件安装情况），
/// 不算配置，所以不进 `Settings`，每次打开面板现算。
fn collect_diag(doc: &SettingsDoc) -> Diag {
    // 设置页是独立进程，本进程的 app_name 内存缓存恒为空；必须问正在运行的
    // xime（D-Bus 推送），拿不到再走本进程的 Hyprland/X11 自查询。
    let focus = match crate::app_name::remote_pushed()
        .ok()
        .flatten()
        .or_else(crate::app_name::current)
    {
        Some(name) => format!("{name}（D-Bus 推送/自查询）"),
        None => "还没收到（本桌面可能不需要装组件，或 xime 刚启动）".to_string(),
    };
    let memory = {
        let entries = crate::app_mode::entries();
        if entries.is_empty() {
            "（空）".to_string()
        } else {
            entries
                .iter()
                .map(|(p, zh)| format!("{p}={}", if *zh { "zh" } else { "en" }))
                .collect::<Vec<_>>()
                .join("  ")
        }
    };
    Diag {
        version: env!("CARGO_PKG_VERSION").to_string(),
        focus,
        hooks: crate::app_hooks::status(),
        config: doc.path().display().to_string(),
        memory,
        active_im: detect_active_im(),
    }
}

/// 命令行改设置。为了让脚本也能用，不做交互确认，直接写盘。
fn set_from_cli(pairs: Vec<(String, String)>) -> Result<(), String> {
    if pairs.is_empty() {
        return Err("--set 后面要跟 id=value".into());
    }
    let mut doc = SettingsDoc::load();
    for (id, raw) in &pairs {
        let value = coerce(&doc, id, raw)?;
        doc.set(id, value)?;
    }
    let path = doc.save()?;
    crate::fcitx_dbus::notify_reload_config();
    println!("已写入 {}", path.display());
    Ok(())
}

/// 把命令行的字符串翻译成 `Value`。
///
/// 需要知道该项本来的类型（`cols` 是整数、`apps` 是表格），所以从当前文档
/// 里取一份现值作为「形状模板」——这样 schema 里加新的数字项时，
/// 这里不用改。
fn coerce(doc: &SettingsDoc, id: &str, raw: &str) -> Result<model::Value, String> {
    use model::Value;
    let cur = doc.get(id).ok_or_else(|| format!("未知设置项：{id}"))?;
    Ok(match cur {
        Value::Int(_) => Value::Int(
            raw.trim()
                .parse()
                .map_err(|_| format!("{id} 需要整数，收到 {raw}"))?,
        ),
        Value::Bool(_) => Value::Bool(
            model::parse_bool_text(raw)
                .ok_or_else(|| format!("{id} 需要开/关（true/false、on/off），收到 {raw}"))?,
        ),
        Value::Table(_) => Value::Table(
            raw.split(',')
                .map(|row| {
                    row.split(':')
                        .map(|s| s.trim().to_string())
                        .collect::<Vec<_>>()
                })
                // 空串代表「清空规则表」
                .filter(|r: &Vec<String>| !(r.len() == 1 && r[0].is_empty()))
                .collect(),
        ),
        _ => Value::Choice(raw.trim().to_string()),
    })
}

fn print_theme(t: &Tokens) {
    let hex = |c: theme::Rgba| format!("#{:02x}{:02x}{:02x}", c.r, c.g, c.b);
    println!("桌面      {}（{}）", t.desk.label(), t.source);
    println!("明暗      {}", if t.dark { "深色" } else { "浅色" });
    println!("背景      {}", hex(t.bg));
    println!("卡片      {}", hex(t.card));
    println!("正文      {}", hex(t.text));
    println!("次要文字  {}", hex(t.text_dim));
    println!("边框      {}", hex(t.border));
    println!("强调色    {}", hex(t.accent));
    println!("强调文字  {}", hex(t.accent_text));
    println!(
        "开关形态  {}",
        if t.switch_capsule {
            "胶囊"
        } else {
            "圆角方块"
        }
    );
    let m = t.metrics;
    println!(
        "度量      圆角 {} / 控件 {}×{} / 行高 {} / 内边距 {} / 字号 {}",
        m.radius_card, m.control_h, m.radius_control, m.row_h, m.pad, m.font_size
    );
}

// ---------------------------------------------------------------------------
// 文本后端：同时也是「FormModel 够不够用」的验证
// ---------------------------------------------------------------------------

/// 只打印、不交互的视图。除了当无 GUI 环境的降级，它的真正作用是**验证
/// 中间表示**：如果将来换成 GTK/Qt 需要的某个信息，在这个后端里表达不出来，
/// 说明 `FormModel` 少字段了——这个后端只有几十行，改起来最快。
struct PrintView;

impl View for PrintView {
    fn run(&mut self, ctl: &mut dyn Controller) -> Result<(), String> {
        let m = ctl.model();
        println!("xime 设置");
        println!();
        for g in &m.groups {
            println!("[{}]", g.title);
            if !g.subtitle.is_empty() {
                println!("  {}", g.subtitle);
            }
            for f in &g.fields {
                if !f.visible {
                    continue;
                }
                print_field(f);
            }
            for a in &g.actions {
                println!("  · {}   （{}）", a.label, a.help);
            }
            println!();
        }
        if let Some(s) = &m.status {
            println!("{}", s.text);
        }
        Ok(())
    }
}

fn print_field(f: &form::FormField) {
    use form::FieldValue;
    let pad = "  ";
    match &f.value {
        FieldValue::Choice { value, options } => {
            let shown = options
                .iter()
                .find(|(k, _)| k == value)
                .map(|(_, v)| v.as_str())
                .unwrap_or(value);
            println!("{pad}{:<12}{shown}", f.label);
        }
        FieldValue::Number { value, .. } => println!("{pad}{:<12}{value}", f.label),
        FieldValue::Bool(b) => println!("{pad}{:<12}{}", f.label, if *b { "开" } else { "关" }),
        FieldValue::Text(s) | FieldValue::ReadOnly(s) => {
            println!("{pad}{:<12}{s}", f.label)
        }
        FieldValue::Table { columns, rows, .. } => {
            println!("{pad}{}（{} 行）", f.label, rows.len());
            if rows.is_empty() {
                println!("{pad}  （空，所有应用都跟随全局）");
            } else {
                for r in rows {
                    println!("{pad}  {}", r.join("  "));
                }
                let _ = columns;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coerce_int_rejects_garbage() {
        let doc = SettingsDoc::load();
        assert!(coerce(&doc, model::id::COLS, "abc").is_err());
        assert_eq!(
            coerce(&doc, model::id::COLS, "5").unwrap(),
            model::Value::Int(5)
        );
    }

    #[test]
    fn coerce_table_parses_colon_rows() {
        let doc = SettingsDoc::load();
        let v = coerce(&doc, model::id::APPS, "konsole:en, workbuddy:zh").unwrap();
        assert_eq!(
            v,
            model::Value::Table(vec![
                vec!["konsole".into(), "en".into()],
                vec!["workbuddy".into(), "zh".into()],
            ])
        );
    }

    #[test]
    fn coerce_empty_table_clears_rules() {
        let doc = SettingsDoc::load();
        assert_eq!(
            coerce(&doc, model::id::APPS, "").unwrap(),
            model::Value::Table(vec![])
        );
    }

    #[test]
    fn gnome_ibus_owner_ignores_activatable_and_parses_owner() {
        let text = "\
org.fcitx.Fcitx5   - - - (activatable) - -
org.freedesktop.IBus 12345 ibus-daemon skyitachi :1.4 user@1000.service - -
";
        assert_eq!(
            gnome_ibus_owner_from_busctl(text).as_deref(),
            Some("ibus-daemon")
        );
        assert_eq!(
            gnome_ibus_owner_from_busctl("org.freedesktop.IBus - - - (activatable) - -"),
            None
        );
    }

    #[test]
    fn switch_actions_are_declared_in_schema() {
        let actions: Vec<&str> = schema::GROUPS
            .iter()
            .flat_map(|g| g.actions.iter().map(|a| a.id))
            .collect();
        assert!(actions.contains(&"action.switch-xime"));
        assert!(actions.contains(&"action.switch-fcitx5"));
        let im_group = schema::GROUPS
            .iter()
            .find(|g| g.id == "im")
            .expect("应有独立输入法切换分组");
        assert!(im_group
            .fields
            .iter()
            .any(|f| f.id == model::id::DIAG_ACTIVE_IM && f.label == "当前输入法"));
    }
}
