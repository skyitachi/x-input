//! Slint 后端：软件渲染 + 自绘窗口。
//!
//! # 为什么还是软件渲染
//!
//! 候选窗已经把 Slint 的软件渲染器接进来了（见 `ui_slint.rs`），设置页
//! 复用同一条管线，不加 winit/femtovg 后端。原因是项目目标是 musl 静态
//! 链接、零动态依赖：`backend-winit` 会拖进 calloop 与 xkbcommon 的 dlopen
//! 依赖，`backend-qt` 更是要整个 Qt。
//!
//! 代价是窗口外壳得自己来：Wayland 下开一个 `xdg_toplevel`，X11 下开一个
//! 普通窗口，把指针与键盘事件翻译成 Slint 的 `WindowEvent`。这一层在
//! `window.rs` 里。
//!
//! # 这一层的职责边界
//!
//! 只做三件事：把 `Tokens` 写进 Slint 的 global、把 `FormModel` 翻译成
//! Slint 的数据结构、把界面回调翻成 `Action`。任何「这个值合不合法」
//! 的判断都不在这里——那是 `model.rs` 的事，它会把错误文案给回来。

use std::path::PathBuf;
use std::rc::Rc;
use std::time::Instant;

use slint::platform::software_renderer::{
    MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType,
};
use slint::platform::{Platform, WindowAdapter};
use slint::{ComponentHandle, ModelRc, VecModel};

use super::apps::{AppCatalog, AppEntry, MAX_PICKER_RESULTS};
use super::form::{Action, FieldValue, FormField, FormGroup, FormModel};
use super::model::{self, Value};
use super::theme::{Rgba, Tokens};
use super::view::{Controller, View};

slint::include_modules!();

pub struct SlintView {
    /// 只渲染一帧写到这个路径，不开窗口。用于在没有桌面的环境里检查布局。
    shot: Option<PathBuf>,
}

impl Default for SlintView {
    fn default() -> Self {
        Self::new()
    }
}

impl SlintView {
    pub fn new() -> SlintView {
        // 排障用：有 XIME_SETTINGS_SHOT 就只出图不开窗口。
        let shot = std::env::var_os("XIME_SETTINGS_SHOT").map(PathBuf::from);
        SlintView { shot }
    }

    /// 渲染一帧并存成 PPM。
    ///
    /// 用 PPM 而不是 PNG：PNG 要 deflate，项目里 tiny-skia 特意关掉了
    /// png-format（只为矢量 emoji 的路径填充，不需要编码）。这个命令只在
    /// 开发期用，P6 格式一行头就够，外部工具都能转。
    fn shoot(&self, ctl: &dyn Controller, path: &std::path::Path) -> Result<(), String> {
        // 默认按初始窗口尺寸；`XIME_SETTINGS_SIZE=1000x800` 可以渲染任意尺寸，
        // 用来验证「窗口被拖大之后布局有没有跟着长」——这类问题在 720x620 下
        // 完全看不出来。
        let (w, h) = std::env::var("XIME_SETTINGS_SIZE")
            .ok()
            .and_then(|s| {
                let (a, b) = s.split_once('x')?;
                Some((a.trim().parse::<u32>().ok()?, b.trim().parse::<u32>().ok()?))
            })
            .filter(|(a, b)| *a >= 200 && *b >= 200)
            .unwrap_or((720, 620));
        let window = install_platform();
        window.set_size(slint::PhysicalSize::new(w, h));

        let ui = SettingsWindow::new().map_err(|e| format!("创建设置窗口失败：{e}"))?;
        push_tokens(&ui, ctl.tokens());
        push_model(&ui, ctl.model());
        // 排障用：XIME_SETTINGS_PAGE=1 直接渲染第二页，省得手动点。
        if let Ok(v) = std::env::var("XIME_SETTINGS_PAGE") {
            if let Ok(n) = v.parse::<i32>() {
                ui.set_current(n);
            }
        }
        ui.show().map_err(|e| format!("show 失败：{e}"))?;

        window.request_redraw();
        let mut buf = vec![PremultipliedRgbaColor::default(); (w * h) as usize];
        window.draw_if_needed(|renderer| {
            // render 返回的是脏区（PhysicalRegion），不是 ()，这里要加分号丢弃
            renderer.render(&mut buf, w as usize);
        });

        // 预乘 ARGB → 直通 RGB（PPM 无 alpha，直接按预乘分量输出会偏暗，
        // 所以这里按 alpha 反预乘回来）
        let mut out = Vec::with_capacity((w * h * 3) as usize);
        for px in &buf {
            let a = px.alpha as u32;
            let un = |v: u8| (v as u32 * 255).checked_div(a).unwrap_or(0).min(255) as u8;
            out.push(un(px.red));
            out.push(un(px.green));
            out.push(un(px.blue));
        }

        let mut file = Vec::with_capacity(out.len() + 32);
        file.extend_from_slice(format!("P6\n{w} {h}\n255\n").as_bytes());
        file.extend_from_slice(&out);
        std::fs::write(path, &file).map_err(|e| format!("写 {} 失败：{e}", path.display()))?;
        eprintln!("xime: 已写出 {}（{w}×{h}）", path.display());
        Ok(())
    }
}

impl View for SlintView {
    fn run(&mut self, ctl: &mut dyn Controller) -> Result<(), String> {
        if let Some(p) = self.shot.clone() {
            return self.shoot(ctl, &p);
        }
        super::window::run(ctl)
    }
}

// ---------------------------------------------------------------------------
// Slint 平台（与候选窗共用一套软件渲染）
// ---------------------------------------------------------------------------

struct SlintPlatform {
    window: Rc<MinimalSoftwareWindow>,
    start: Instant,
}

impl Platform for SlintPlatform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.window.clone())
    }

    fn duration_since_start(&self) -> std::time::Duration {
        self.start.elapsed()
    }
}

pub(crate) fn install_platform() -> Rc<MinimalSoftwareWindow> {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    // set_platform 全进程只能成功一次。设置页是独立子命令，正常情况下
    // 这里就是第一次；已经设过（比如同进程里先渲染过一次）就沿用。
    let _ = slint::platform::set_platform(Box::new(SlintPlatform {
        window: window.clone(),
        start: Instant::now(),
    }));
    window
}

// ---------------------------------------------------------------------------
// 令牌与数据下发
// ---------------------------------------------------------------------------

fn to_slint_color(c: Rgba) -> slint::Color {
    slint::Color::from_argb_u8(c.a, c.r, c.g, c.b)
}

pub(crate) fn push_tokens(ui: &SettingsWindow, t: &Tokens) {
    // 注意这里是 Slint 的 `Skin` global，不是 Rust 的 `theme::Tokens`——
    // 两者同名会让 `global::<Tokens>()` 解析到本地的结构体上去。
    let g = ui.global::<Skin>();
    g.set_bg(to_slint_color(t.bg));
    g.set_surface(to_slint_color(t.surface));
    g.set_card(to_slint_color(t.card));
    g.set_text(to_slint_color(t.text));
    g.set_text_dim(to_slint_color(t.text_dim));
    g.set_border(to_slint_color(t.border));
    g.set_accent(to_slint_color(t.accent));
    g.set_accent_text(to_slint_color(t.accent_text));
    g.set_accent_hover(to_slint_color(t.accent_hover));
    g.set_danger(to_slint_color(t.danger));
    g.set_success(to_slint_color(t.success));
    g.set_track(to_slint_color(t.track));
    g.set_hover(to_slint_color(t.hover));
    let m = t.metrics;
    g.set_radius_window(m.radius_window);
    g.set_radius_card(m.radius_card);
    g.set_radius_control(m.radius_control);
    g.set_control_h(m.control_h);
    g.set_row_h(m.row_h);
    g.set_pad(m.pad);
    g.set_gap(m.gap);
    g.set_font_size(m.font_size);
    g.set_title_size(m.title_size);
    g.set_body_size(m.body_size);
    g.set_title_h(m.title_h);
    g.set_switch_capsule(t.switch_capsule);
}

pub(crate) fn push_model(ui: &SettingsWindow, model: &FormModel) {
    let groups: Vec<GroupData> = model.groups.iter().map(to_group).collect();
    ui.set_groups(ModelRc::new(VecModel::from(groups)));
    ui.set_dirty(model.dirty);
    if let Some(s) = &model.status {
        ui.set_status_text(s.text.clone().into());
        ui.set_status_ok(s.ok);
    }
}

fn to_group(g: &FormGroup) -> GroupData {
    // 这里就把不可见的项滤掉，而不是交给界面用 `visible: false` 藏起来。
    // Slint 的布局里 `visible: false` 的元素仍然占位：横排布局下「列数」
    // 不适用，但它在界面上照样占了一整行的高度，让每行之间凭空多出一段空白。
    let fields: Vec<FieldData> = g
        .fields
        .iter()
        .filter(|f| f.visible)
        .map(to_field)
        .collect();
    let actions: Vec<ActionData> = g
        .actions
        .iter()
        .map(|a| ActionData {
            id: a.id.clone().into(),
            label: a.label.clone().into(),
            help: a.help.clone().into(),
        })
        .collect();
    GroupData {
        id: g.id.clone().into(),
        title: g.title.clone().into(),
        subtitle: g.subtitle.clone().into(),
        fields: ModelRc::new(VecModel::from(fields)),
        actions: ModelRc::new(VecModel::from(actions)),
    }
}

fn to_field(f: &FormField) -> FieldData {
    let (kind, value, options, selected, num, num_min, num_max, rows) = match &f.value {
        FieldValue::Choice { value, options } => {
            let opts: Vec<ChoiceOption> = options
                .iter()
                .map(|(k, v)| ChoiceOption {
                    id: k.clone().into(),
                    label: v.clone().into(),
                })
                .collect();
            // 选中下标在这里算。界面侧按 value 反查要遍历数组，
            // 每个后端都得重写一遍，不如统一在 Rust 里算好。
            let sel = options.iter().position(|(k, _)| k == value).unwrap_or(0) as i32;
            (
                0,
                value.clone(),
                ModelRc::new(VecModel::from(opts)),
                sel,
                0,
                0,
                0,
                ModelRc::new(VecModel::from(Vec::<TableRow>::new())),
            )
        }
        FieldValue::Number {
            value,
            min,
            max,
            step: _,
        } => (
            1,
            value.to_string(),
            ModelRc::new(VecModel::from(Vec::<ChoiceOption>::new())),
            0,
            *value as i32,
            *min as i32,
            *max as i32,
            ModelRc::new(VecModel::from(Vec::<TableRow>::new())),
        ),
        FieldValue::Table { rows, .. } => {
            let rs: Vec<TableRow> = rows
                .iter()
                .map(|r| TableRow {
                    pattern: r.first().cloned().unwrap_or_default().into(),
                    mode: r.get(1).cloned().unwrap_or_default().into(),
                })
                .collect();
            (
                2,
                String::new(),
                ModelRc::new(VecModel::from(Vec::<ChoiceOption>::new())),
                0,
                0,
                0,
                0,
                ModelRc::new(VecModel::from(rs)),
            )
        }
        FieldValue::Text(s) | FieldValue::ReadOnly(s) => (
            3,
            s.clone(),
            ModelRc::new(VecModel::from(Vec::<ChoiceOption>::new())),
            0,
            0,
            0,
            0,
            ModelRc::new(VecModel::from(Vec::<TableRow>::new())),
        ),
        FieldValue::Bool(b) => {
            let options = vec![
                ChoiceOption {
                    id: "on".into(),
                    label: "开".into(),
                },
                ChoiceOption {
                    id: "off".into(),
                    label: "关".into(),
                },
            ];
            (
                0,
                if *b { "on" } else { "off" }.to_string(),
                ModelRc::new(VecModel::from(options)),
                if *b { 0 } else { 1 },
                0,
                0,
                0,
                ModelRc::new(VecModel::from(Vec::<TableRow>::new())),
            )
        }
    };

    FieldData {
        id: f.id.clone().into(),
        label: f.label.clone().into(),
        help: f.help.clone().into(),
        kind,
        visible: f.visible,
        value: value.into(),
        options,
        selected,
        num,
        num_min,
        num_max,
        rows,
    }
}

/// 把界面的回调接到 `Controller` 上。
///
/// 用「命令队列」而不是让闭包直接拿着 `&mut dyn Controller`：Slint 的回调
/// 要求 `'static`，而控制器是调用方借给我们的可变引用，闭包捕获不了。
/// 队列还顺带解决了重入问题——回调里改数据、改数据又触发重画，很容易
/// 在 Slint 自己的事件派发中途动它的模型，那会 panic。
#[derive(Clone, Debug)]
pub(crate) enum Cmd {
    Set(String, String),
    SetNumber(String, i32),
    TableAdd(String, String, String),
    TableRemove(String, i32),
    Run(String),
    Save,
    Revert,
    Close,
    /// 用户按住标题栏。这不是「改设置」，是窗口操作，所以由窗口外壳
    /// 自己处理（`xdg_toplevel.move`），不走 `Controller`。
    Drag,
    // 程序选择器：只改 UI 状态，不重建 groups 模型，避免搜索框丢焦点。
    PickerToggle,
    PickerQuery(String),
    PickerMove(i32),
    PickerSelect(i32),
    PickerConfirm,
    PickerClose,
}

pub(crate) fn wire_callbacks(ui: &SettingsWindow, tx: std::rc::Rc<std::cell::RefCell<Vec<Cmd>>>) {
    let q = tx.clone();
    ui.on_set_value(move |id, v| {
        q.borrow_mut().push(Cmd::Set(id.to_string(), v.to_string()));
    });
    let q = tx.clone();
    ui.on_set_number(move |id, n| {
        q.borrow_mut().push(Cmd::SetNumber(id.to_string(), n));
    });
    let q = tx.clone();
    ui.on_table_add(move |id, pattern, mode| {
        q.borrow_mut().push(Cmd::TableAdd(
            id.to_string(),
            pattern.to_string(),
            mode.to_string(),
        ));
    });
    let q = tx.clone();
    ui.on_table_remove(move |id, row| {
        q.borrow_mut().push(Cmd::TableRemove(id.to_string(), row));
    });
    let q = tx.clone();
    ui.on_run_action(move |id| {
        q.borrow_mut().push(Cmd::Run(id.to_string()));
    });
    let q = tx.clone();
    ui.on_drag_requested(move || {
        q.borrow_mut().push(Cmd::Drag);
    });
    let q = tx.clone();
    ui.on_save_requested(move || {
        q.borrow_mut().push(Cmd::Save);
    });
    let q = tx.clone();
    ui.on_revert_requested(move || {
        q.borrow_mut().push(Cmd::Revert);
    });
    let q = tx.clone();
    ui.on_close_requested(move || {
        q.borrow_mut().push(Cmd::Close);
    });
    let q = tx.clone();
    ui.on_picker_toggle(move || {
        q.borrow_mut().push(Cmd::PickerToggle);
    });
    let q = tx.clone();
    ui.on_picker_query_changed(move |query| {
        q.borrow_mut().push(Cmd::PickerQuery(query.to_string()));
    });
    let q = tx.clone();
    ui.on_picker_move(move |delta| {
        q.borrow_mut().push(Cmd::PickerMove(delta));
    });
    let q = tx.clone();
    ui.on_picker_select(move |idx| {
        q.borrow_mut().push(Cmd::PickerSelect(idx));
    });
    let q = tx.clone();
    ui.on_picker_confirm(move || {
        q.borrow_mut().push(Cmd::PickerConfirm);
    });
    let q = tx.clone();
    ui.on_picker_close(move || {
        q.borrow_mut().push(Cmd::PickerClose);
    });
}

/// 执行一条命令。返回 true 表示要继续跑（false = 用户要关窗）。
pub(crate) fn exec(cmd: Cmd, ctl: &mut dyn Controller) -> bool {
    match cmd {
        Cmd::Set(id, v) => {
            let _ = ctl.apply(Action::Set {
                id,
                value: Value::Choice(v),
            });
        }
        Cmd::SetNumber(id, n) => {
            let _ = ctl.apply(Action::Set {
                id,
                value: Value::Int(n as i64),
            });
        }
        Cmd::TableAdd(id, pattern, mode) => {
            if let Some(rows) = current_rows(ctl, &id) {
                let mut rows = rows;
                // upsert：同一程序名只保留一行，后写入的模式覆盖旧值。
                if let Some(pos) = rows.iter().position(|r| {
                    r.first()
                        .map(|p| p.eq_ignore_ascii_case(&pattern))
                        .unwrap_or(false)
                }) {
                    rows[pos] = vec![pattern, mode];
                } else {
                    rows.push(vec![pattern, mode]);
                }
                // 序列化格式与命令行 --set 一致：`a:en,b:zh`
                let _ = ctl.apply(Action::Set {
                    id,
                    value: Value::Text(encode_rows(&rows)),
                });
            }
        }
        Cmd::TableRemove(id, row) => {
            if let Some(mut rows) = current_rows(ctl, &id) {
                if row >= 0 && (row as usize) < rows.len() {
                    rows.remove(row as usize);
                    let _ = ctl.apply(Action::Set {
                        id,
                        value: Value::Text(encode_rows(&rows)),
                    });
                }
            }
        }
        Cmd::Run(id) => {
            let _ = ctl.apply(Action::Run { id });
        }
        Cmd::Save => {
            let _ = ctl.save();
        }
        Cmd::Revert => ctl.revert(),
        Cmd::Close => return false,
        // 窗口外壳在 exec 之前就把 Drag 截走了，走到这里是排障路径
        Cmd::Drag => {}
        // 选择器命令由 PickerState 处理，不会走到 exec
        Cmd::PickerToggle
        | Cmd::PickerQuery(_)
        | Cmd::PickerMove(_)
        | Cmd::PickerSelect(_)
        | Cmd::PickerConfirm
        | Cmd::PickerClose => {}
    }
    true
}

/// 程序选择器的运行时状态。
///
/// 目录只在第一次展开时扫描；之后过滤、移动高亮都是纯内存操作。
/// 所有方法只改 `picker-*` 顶层属性，**不调用 `push_model`**，这样搜索框
/// 的文本与焦点不会被重建掉。
pub(crate) struct PickerState {
    catalog: Option<AppCatalog>,
    items: Vec<AppEntry>,
    query: String,
    selected: i32,
    truncated: bool,
}

impl PickerState {
    pub(crate) fn new() -> PickerState {
        PickerState {
            catalog: None,
            items: Vec::new(),
            query: String::new(),
            selected: 0,
            truncated: false,
        }
    }

    /// 测试入口：注入确定性目录，不依赖宿主机安装的软件。
    #[cfg(test)]
    pub(crate) fn with_catalog(catalog: AppCatalog) -> PickerState {
        PickerState {
            catalog: Some(catalog),
            items: Vec::new(),
            query: String::new(),
            selected: 0,
            truncated: false,
        }
    }

    fn ensure_catalog(&mut self) {
        if self.catalog.is_none() {
            self.catalog = Some(AppCatalog::load());
        }
    }

    fn configured_keys(ctl: &dyn Controller) -> std::collections::HashSet<String> {
        current_rows(ctl, model::id::APPS)
            .unwrap_or_default()
            .into_iter()
            .filter_map(|r| r.into_iter().next())
            .map(|p| p.to_lowercase())
            .collect()
    }

    fn refresh(&mut self, ui: &SettingsWindow, ctl: &dyn Controller) {
        self.ensure_catalog();
        let Some(catalog) = self.catalog.as_ref() else {
            return;
        };
        let (hits, truncated) = catalog.search(&self.query, MAX_PICKER_RESULTS);
        self.items = hits.into_iter().cloned().collect();
        self.truncated = truncated;
        if self.items.is_empty() {
            self.selected = 0;
        } else {
            let last = self.items.len() as i32 - 1;
            self.selected = self.selected.clamp(0, last);
        }

        let configured = Self::configured_keys(ctl);
        let candidates: Vec<AppCandidate> = self
            .items
            .iter()
            .map(|e| {
                let detail = if e.subtitle == e.key {
                    e.key.clone()
                } else {
                    format!("{} · {}", e.key, e.subtitle)
                };
                AppCandidate {
                    key: e.key.clone().into(),
                    name: e.display_name.clone().into(),
                    detail: detail.into(),
                    configured: configured.contains(&e.key.to_lowercase()),
                }
            })
            .collect();
        ui.set_picker_items(ModelRc::new(VecModel::from(candidates)));
        ui.set_picker_selected(self.selected);
        ui.set_picker_truncated(self.truncated);
    }

    fn reset(&mut self, ui: &SettingsWindow) {
        self.query.clear();
        self.items.clear();
        self.selected = 0;
        self.truncated = false;
        ui.set_picker_query("".into());
        ui.set_picker_open(false);
        ui.set_picker_selected(0);
        ui.set_picker_truncated(false);
        ui.set_picker_items(ModelRc::new(VecModel::from(Vec::<AppCandidate>::new())));
    }

    fn add_key(
        &mut self,
        key: &str,
        mode: &str,
        ui: &SettingsWindow,
        ctl: &mut dyn Controller,
    ) -> bool {
        let mode = if mode.eq_ignore_ascii_case("zh") {
            "zh"
        } else {
            "en"
        };
        let _ = exec(
            Cmd::TableAdd(
                model::id::APPS.to_string(),
                key.to_string(),
                mode.to_string(),
            ),
            ctl,
        );
        self.reset(ui);
        true
    }

    fn choose(&mut self, idx: i32, ui: &SettingsWindow, ctl: &mut dyn Controller) -> bool {
        if idx < 0 {
            return false;
        }
        let Some(entry) = self.items.get(idx as usize) else {
            return false;
        };
        let key = entry.key.clone();
        let mode = ui.get_picker_mode().to_string();
        self.add_key(&key, &mode, ui, ctl)
    }

    /// 处理选择器命令。`None` = 不是选择器命令，交回原 `exec`。
    /// `Some(true)` = 数据模型变了，调用方需要 `push_model`；
    /// `Some(false)` = 只改了 UI 状态，调用方只需重画。
    pub(crate) fn handle(
        &mut self,
        cmd: &Cmd,
        ui: &SettingsWindow,
        ctl: &mut dyn Controller,
    ) -> Option<bool> {
        match cmd {
            Cmd::PickerToggle => {
                let open = !ui.get_picker_open();
                if open {
                    self.query = ui.get_picker_query().to_string();
                    self.selected = 0;
                    self.refresh(ui, ctl);
                }
                ui.set_picker_open(open);
                Some(false)
            }
            Cmd::PickerQuery(q) => {
                self.query = q.clone();
                self.selected = 0;
                ui.set_picker_query(q.clone().into());
                self.refresh(ui, ctl);
                ui.set_picker_open(true);
                Some(false)
            }
            Cmd::PickerMove(delta) => {
                if ui.get_picker_open() && !self.items.is_empty() {
                    let last = self.items.len() as i32 - 1;
                    self.selected = (self.selected + delta).clamp(0, last);
                    ui.set_picker_selected(self.selected);
                }
                Some(false)
            }
            Cmd::PickerSelect(idx) => Some(self.choose(*idx, ui, ctl)),
            Cmd::PickerConfirm => {
                if !ui.get_picker_open() {
                    return Some(false);
                }
                if !self.items.is_empty() {
                    Some(self.choose(self.selected, ui, ctl))
                } else {
                    let q = self.query.trim().to_string();
                    if q.is_empty() {
                        Some(false)
                    } else {
                        let mode = ui.get_picker_mode().to_string();
                        Some(self.add_key(&q, &mode, ui, ctl))
                    }
                }
            }
            Cmd::PickerClose => {
                ui.set_picker_open(false);
                Some(false)
            }
            _ => None,
        }
    }

    /// 表格增删后刷新「已配置」角标，不重建 groups 模型。
    pub(crate) fn sync_configured(&self, ui: &SettingsWindow, ctl: &dyn Controller) {
        if self.items.is_empty() {
            return;
        }
        let configured = Self::configured_keys(ctl);
        let candidates: Vec<AppCandidate> = self
            .items
            .iter()
            .map(|e| {
                let detail = if e.subtitle == e.key {
                    e.key.clone()
                } else {
                    format!("{} · {}", e.key, e.subtitle)
                };
                AppCandidate {
                    key: e.key.clone().into(),
                    name: e.display_name.clone().into(),
                    detail: detail.into(),
                    configured: configured.contains(&e.key.to_lowercase()),
                }
            })
            .collect();
        ui.set_picker_items(ModelRc::new(VecModel::from(candidates)));
    }
}

/// 取一个表格项的当前行。界面只报告「删第 i 行」，实际内容得从模型拿，
/// 不然界面上显示的和真正会写的会不一致。
fn current_rows(ctl: &dyn Controller, id: &str) -> Option<Vec<Vec<String>>> {
    ctl.model().field(id).and_then(|f| match &f.value {
        FieldValue::Table { rows, .. } => Some(rows.clone()),
        _ => None,
    })
}

fn encode_rows(rows: &[Vec<String>]) -> String {
    rows.iter()
        .map(|r| {
            format!(
                "{}:{}",
                r.first().map(String::as_str).unwrap_or(""),
                r.get(1).map(String::as_str).unwrap_or("en")
            )
        })
        .collect::<Vec<_>>()
        .join(",")
}

#[cfg(test)]
mod tests {
    use super::*;
    // ModelRc 的 row_count / row_data 由 Model trait 提供
    use crate::settings::form::Diag;
    use crate::settings::model::SettingsDoc;
    use slint::Model;

    #[test]
    fn field_mapping_covers_every_kind() {
        let doc = SettingsDoc::load();
        let mut m = FormModel::build(&doc, &Diag::default());
        m.refresh_visibility();
        for g in &m.groups {
            for f in &g.fields {
                let d = to_field(f);
                assert_eq!(d.id.as_str(), f.id, "id 必须原样带过去");
            }
        }
    }

    #[test]
    fn choice_selected_index_matches_value() {
        let doc = SettingsDoc::load();
        let m = FormModel::build(&doc, &Diag::default());
        let layout = m
            .field(crate::settings::model::id::LAYOUT)
            .expect("没有布局项");
        let d = to_field(layout);
        assert_eq!(d.kind, 0, "布局应当是分段选择");
        let sel = d.selected as usize;
        assert_eq!(
            d.options.row_data(sel).unwrap().id.as_str(),
            d.value.as_str(),
            "selected 下标必须指向当前值"
        );
    }

    #[test]
    fn app_rows_map_to_table_rows() {
        let s = crate::config::Settings {
            apps: vec![crate::config::AppRule {
                pattern: "konsole".into(),
                chinese: false,
            }],
            ..Default::default()
        };
        let doc = {
            let mut d = SettingsDoc::load();
            d.settings = s;
            d
        };
        let m = FormModel::build(&doc, &Diag::default());
        let f = m.field(crate::settings::model::id::APPS).unwrap();
        let d = to_field(f);
        assert_eq!(d.kind, 2);
        assert_eq!(d.rows.row_count(), 1);
        assert_eq!(d.rows.row_data(0).unwrap().pattern.as_str(), "konsole");
        assert_eq!(d.rows.row_data(0).unwrap().mode.as_str(), "en");
    }

    #[test]
    fn value_roundtrip_from_ui_string() {
        // 界面回调给的是字符串，必须能还原成 model 能吃的 Value
        let v = Value::Choice("dark".into());
        assert_eq!(v.as_str(), "dark");
    }

    // -----------------------------------------------------------------------
    // 端到端：界面回调 → 命令队列 → Controller → config.ini 增量写回
    // -----------------------------------------------------------------------

    /// 跑一遍队列里的命令，再把新快照推回界面（和 window.rs 的主循环一致）。
    fn pump(
        ui: &SettingsWindow,
        ctl: &mut crate::settings::App,
        q: &Rc<std::cell::RefCell<Vec<Cmd>>>,
    ) {
        let pending: Vec<Cmd> = q.borrow_mut().drain(..).collect();
        assert!(!pending.is_empty(), "界面回调没有产生命令，接线断了");
        for c in pending {
            assert!(exec(c, ctl), "不该在这条路径上关窗");
        }
        push_model(ui, ctl.model());
    }

    #[test]
    fn ui_callbacks_reach_the_config_file() {
        use crate::settings::model::id;
        use crate::settings::App;

        let dir = std::env::temp_dir().join(format!("xime-settings-e2e-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.ini");
        // 带注释、带别的段：保存时这些必须原样留着
        let original = concat!(
            "# 手写的说明，不能被设置页抹掉\n",
            "[xime]\n",
            "layout = horizontal\n",
            "cols = 5\n",
            "theme = dark\n",
            "\n",
            "[apps]\n",
            "konsole = en\n",
            "\n",
            "[other]\n",
            "keep = me\n",
        );
        std::fs::write(&path, original).unwrap();

        let doc = SettingsDoc::from_text(path.clone(), original);
        let mut ctl = App::with_doc(doc);

        let window = install_platform();
        window.set_size(slint::PhysicalSize::new(720, 620));
        let ui = SettingsWindow::new().unwrap();
        let q: Rc<std::cell::RefCell<Vec<Cmd>>> = Rc::new(std::cell::RefCell::new(Vec::new()));
        wire_callbacks(&ui, q.clone());
        push_tokens(&ui, ctl.tokens());
        push_model(&ui, ctl.model());

        // 一开始不该有改动，底栏的「保存」应当是灰的
        assert!(!ui.get_dirty(), "刚打开就显示有改动");

        // 1. 点分段按钮：横排 → 网格。列数项应随之出现。
        ui.invoke_set_value(id::LAYOUT.into(), "grid".into());
        pump(&ui, &mut ctl, &q);
        match &ctl.model().field(id::LAYOUT).unwrap().value {
            FieldValue::Choice { value, .. } => assert_eq!(value, "grid"),
            other => panic!("布局不是选择项：{other:?}"),
        }
        assert!(
            ctl.model().field(id::COLS).unwrap().visible,
            "切到网格布局后列数应当可见"
        );
        assert!(ui.get_dirty(), "改完之后「保存」还灰着");

        // 2. 表格加一行、删一行
        ui.invoke_table_add(id::APPS.into(), "alacritty".into(), "zh".into());
        pump(&ui, &mut ctl, &q);
        ui.invoke_table_add(id::APPS.into(), "firefox".into(), "en".into());
        pump(&ui, &mut ctl, &q);
        let rows = |ctl: &App| -> Vec<Vec<String>> {
            match &ctl.model().field(id::APPS).unwrap().value {
                FieldValue::Table { rows, .. } => rows.clone(),
                other => panic!("apps 不是表格：{other:?}"),
            }
        };
        // model 里按 pattern 排序，所以行序固定；原来那条 konsole 也在
        let pair = |a: &str, b: &str| vec![a.to_string(), b.to_string()];
        assert_eq!(
            rows(&ctl),
            vec![
                pair("alacritty", "zh"),
                pair("firefox", "en"),
                pair("konsole", "en")
            ]
        );

        // 删掉表里第 1 行（alacritty），且必须删的是模型里的那一行，
        // 不是界面上显示的那一行
        ui.invoke_table_remove(id::APPS.into(), 0);
        pump(&ui, &mut ctl, &q);
        assert_eq!(
            rows(&ctl),
            vec![pair("firefox", "en"), pair("konsole", "en")]
        );

        // 3. 数字项
        ui.invoke_set_number(id::COLS.into(), 4);
        pump(&ui, &mut ctl, &q);
        match ctl.model().field(id::COLS).unwrap().value {
            FieldValue::Number { value, .. } => assert_eq!(value, 4),
            ref other => panic!("列数不是数字项：{other:?}"),
        }

        // 4. 保存
        ui.invoke_save_requested();
        pump(&ui, &mut ctl, &q);
        assert!(!ui.get_dirty(), "保存之后还显示有改动");

        let written = std::fs::read_to_string(&path).unwrap();
        assert!(written.contains("# 手写的说明"), "注释被抹了：\n{written}");
        assert!(
            written.contains("layout = grid"),
            "布局没写进去：\n{written}"
        );
        assert!(written.contains("cols = 4"), "列数没写进去：\n{written}");
        assert!(
            written.contains("theme = dark"),
            "没改的键被动了：\n{written}"
        );
        assert!(
            written.contains("[other]") && written.contains("keep = me"),
            "别的段被动了：\n{written}"
        );
        let apps = written.split("[apps]").nth(1).unwrap();
        let apps = apps.split("[other]").next().unwrap();
        assert!(
            apps.contains("firefox = en"),
            "[apps] 少了新规则：\n{written}"
        );
        assert!(!apps.contains("alacritty"), "删掉的行还在：\n{written}");
        assert!(
            apps.contains("konsole = en"),
            "原有的规则被顺手删了：\n{written}"
        );

        // 备份是原文，不是改后的
        let bak = std::fs::read_to_string(dir.join("config.ini.bak")).unwrap();
        assert_eq!(bak, original, "备份应当是打开时的原文");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn close_is_refused_once_when_dirty() {
        // try_close 依赖 Wayland 窗口，这里只验它依据的判断：
        // 改过之后 is_dirty 为真，保存之后回到假。
        use crate::settings::model::id;
        use crate::settings::{App, Controller};

        let dir = std::env::temp_dir().join(format!("xime-settings-dirty-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.ini");
        std::fs::write(&path, "[xime]\nlayout = horizontal\n").unwrap();

        let mut ctl = App::with_doc(SettingsDoc::from_text(
            path.clone(),
            "[xime]\nlayout = horizontal\n",
        ));
        assert!(!ctl.is_dirty());
        ctl.apply(Action::Set {
            id: id::LAYOUT.into(),
            value: Value::Choice("vertical".into()),
        })
        .unwrap();
        assert!(ctl.is_dirty(), "改完还是干净的就说明脏判定没接上");
        ctl.save().unwrap();
        assert!(!ctl.is_dirty());

        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod pointer {
    use super::*;
    use crate::settings::form::Diag;
    use crate::settings::model::{id, SettingsDoc};
    use crate::settings::theme::Tokens;
    use slint::platform::{PointerEventButton, WindowEvent};
    use slint::{ComponentHandle, LogicalPosition, Model};
    use std::collections::BTreeSet;

    /// 真实指针事件：移动 → 按下 → 抬起，落在窗口坐标上。
    ///
    /// 不直接用 `invoke_*`：那只证明「回调接上了」，不证明「点到的控件是对的」。
    /// 坐标必须和 `ui/settings.slint` 里的布局常量一致，改了布局这里要跟着改。
    fn click(ui: &SettingsWindow, x: f32, y: f32) {
        let win = ui.window();
        let pt = LogicalPosition::new(x, y);
        win.dispatch_event(WindowEvent::PointerMoved { position: pt });
        win.dispatch_event(WindowEvent::PointerPressed {
            position: pt,
            button: PointerEventButton::Left,
        });
        win.dispatch_event(WindowEvent::PointerReleased {
            position: pt,
            button: PointerEventButton::Left,
        });
    }

    /// 建一页能点的界面。返回 (窗口适配器, 界面, 命令队列)。
    fn setup(
        m: &FormModel,
    ) -> (
        Rc<MinimalSoftwareWindow>,
        SettingsWindow,
        Rc<std::cell::RefCell<Vec<Cmd>>>,
    ) {
        let w = install_platform();
        w.set_size(slint::PhysicalSize::new(720, 620));
        let ui = SettingsWindow::new().unwrap();
        // 令牌必须先下发：度量全挂在 Skin 这个 global 上，没有它所有行高、
        // 内边距都是 0，控件会挤成一团，点哪都点不中。
        push_tokens(&ui, &Tokens::detect());
        push_model(&ui, m);
        ui.show().unwrap();
        w.request_redraw();
        let mut buf =
            vec![slint::platform::software_renderer::PremultipliedRgbaColor::default(); 720 * 620];
        // 首帧必须画一次，Slint 才算完成布局
        w.draw_if_needed(|r| {
            r.render(&mut buf, 720);
        });
        let q: Rc<std::cell::RefCell<Vec<Cmd>>> = Rc::new(std::cell::RefCell::new(Vec::new()));
        wire_callbacks(&ui, q.clone());
        (w, ui, q)
    }

    fn take(q: &Rc<std::cell::RefCell<Vec<Cmd>>>) -> Vec<Cmd> {
        q.borrow_mut().drain(..).collect()
    }

    #[test]
    fn sidebar_clicks_switch_pages() {
        let doc = SettingsDoc::load();
        let mut m = FormModel::build(&doc, &Diag::default());
        m.refresh_visibility();
        let (_w, ui, q) = setup(&m);

        // 布局常量来自 ui/settings.slint：自绘标题栏 title-h，内边距 pad，
        // 侧栏里的「设置」26、项间距 2、导航按钮 38。
        // 标题栏只在本桌面没有服务端装饰时出现，测试里默认是显示的。
        let m0 = Tokens::detect().metrics;
        let (head, gap, btn) = (26.0f32, 2.0f32, 38.0f32);
        let page_count = ui.get_groups().row_count() as i32;
        assert!(page_count >= 4, "应有输入法/外观/按应用/诊断至少四个分组");
        for i in 0..page_count {
            ui.set_current(0);
            let y = m0.title_h + m0.pad + head + gap + (btn + gap) * i as f32 + btn / 2.0;
            click(&ui, 84.0, y);
            assert_eq!(ui.get_current(), i, "点第 {i} 个导航按钮没切到第 {i} 页");
        }
        assert!(take(&q).is_empty(), "切页不该产生写操作");
    }

    #[test]
    fn segment_click_emits_the_value_under_the_cursor() {
        let doc = SettingsDoc::load();
        let mut m = FormModel::build(&doc, &Diag::default());
        m.refresh_visibility();
        let appearance_page = m
            .groups
            .iter()
            .position(|g| g.id == "appearance")
            .expect("缺少外观分组") as i32;
        let (_w, ui, q) = setup(&m);
        ui.set_current(appearance_page);

        // 「布局」是外观页第一行，分段控件靠右。不写死 y：横向扫过整行，
        // 收集点出来的值，再和 schema 里的三个选项对账。
        let tb = Tokens::detect().metrics.title_h as i32;
        let mut hit = BTreeSet::new();
        for y in (tb + 80..tb + 150).step_by(4) {
            for x in (200..710).step_by(6) {
                click(&ui, x as f32, y as f32);
                for c in take(&q) {
                    if let Cmd::Set(k, v) = c {
                        assert_eq!(k, id::LAYOUT, "这一页只有布局是分段控件");
                        hit.insert(v);
                    }
                }
            }
        }
        // 当前值那一格点下去不会发命令，所以第一轮只能收到另外两个
        assert!(
            hit.contains("vertical") && hit.contains("grid"),
            "扫到的值：{hit:?}"
        );

        // 切到竖排，再扫一遍，这次应当能点到「横排」
        click(&ui, 575.0, (tb + 103) as f32);
        let got = take(&q);
        assert!(
            got.iter()
                .any(|c| matches!(c, Cmd::Set(k, v) if k == id::LAYOUT && v == "vertical")),
            "点竖排没发出对应的值：{got:?}"
        );
        let mut back = BTreeSet::new();
        for y in (tb + 80..tb + 150).step_by(4) {
            for x in (200..710).step_by(6) {
                click(&ui, x as f32, y as f32);
                for c in take(&q) {
                    if let Cmd::Set(_, v) = c {
                        back.insert(v);
                    }
                }
            }
        }
        assert!(
            back.contains("horizontal"),
            "改成竖排后点不回横排，扫到：{back:?}"
        );
    }

    #[test]
    fn footer_buttons_are_clickable() {
        let doc = SettingsDoc::load();
        let mut m = FormModel::build(&doc, &Diag::default());
        m.refresh_visibility();
        let (_w, ui, q) = setup(&m);

        // 底栏在窗口最下面。「关闭」永远可用；「保存」在没改动时是禁用的，
        // 顺便验证禁用态真的收不到点击。
        click(&ui, 680.0, 596.0);
        assert!(
            matches!(take(&q).as_slice(), [Cmd::Close]),
            "右下角应当是关闭按钮"
        );

        click(&ui, 600.0, 596.0);
        assert!(take(&q).is_empty(), "没有改动时保存按钮不该响应点击");
    }

    // -----------------------------------------------------------------------
    // 程序选择器：确定性目录 + 命令队列
    // -----------------------------------------------------------------------

    fn picker_catalog(tag: &str) -> (AppCatalog, std::path::PathBuf) {
        let dir =
            std::env::temp_dir().join(format!("xime-picker-test-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("org.kde.konsole.desktop"),
            "[Desktop Entry]\nType=Application\nName=Konsole\nName[zh_CN]=终端\nExec=konsole\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("firefox.desktop"),
            "[Desktop Entry]\nType=Application\nName=Firefox\nExec=firefox\n",
        )
        .unwrap();
        let cat = AppCatalog::from_sources(None, Vec::new(), std::slice::from_ref(&dir), false);
        (cat, dir)
    }

    fn picker_app(tag: &str) -> crate::settings::App {
        let dir =
            std::env::temp_dir().join(format!("xime-picker-ctl-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.ini");
        let original = "[xime]\ncols = 3\n";
        std::fs::write(&path, original).unwrap();
        crate::settings::App::with_doc(SettingsDoc::from_text(path, original))
    }

    fn picker_ui(ctl: &crate::settings::App) -> SettingsWindow {
        let _w = install_platform();
        let ui = SettingsWindow::new().unwrap();
        push_tokens(&ui, ctl.tokens());
        push_model(&ui, ctl.model());
        ui
    }

    fn apps_rows(ctl: &crate::settings::App) -> Vec<Vec<String>> {
        current_rows(ctl, id::APPS).unwrap_or_default()
    }

    #[test]
    fn picker_search_filters_and_enter_adds_normalized_key() {
        let (cat, dir) = picker_catalog("confirm");
        let mut ctl = picker_app("confirm");
        let ui = picker_ui(&ctl);
        let mut picker = PickerState::with_catalog(cat);

        assert_eq!(
            picker.handle(&Cmd::PickerQuery("kon".into()), &ui, &mut ctl),
            Some(false)
        );
        assert!(ui.get_picker_open());
        assert_eq!(ui.get_picker_items().row_count(), 1);
        assert_eq!(
            ui.get_picker_items().row_data(0).unwrap().key.as_str(),
            "konsole"
        );

        assert_eq!(
            picker.handle(&Cmd::PickerConfirm, &ui, &mut ctl),
            Some(true)
        );
        assert!(!ui.get_picker_open());
        assert_eq!(
            apps_rows(&ctl),
            vec![vec!["konsole".to_string(), "en".to_string()]]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn picker_reselecting_existing_app_updates_mode_without_duplicate() {
        let (cat, dir) = picker_catalog("upsert");
        let mut ctl = picker_app("upsert");
        let ui = picker_ui(&ctl);
        let mut picker = PickerState::with_catalog(cat);

        ui.set_picker_mode("en".into());
        let _ = picker.handle(&Cmd::PickerQuery("kon".into()), &ui, &mut ctl);
        let _ = picker.handle(&Cmd::PickerConfirm, &ui, &mut ctl);
        assert_eq!(apps_rows(&ctl).len(), 1);

        ui.set_picker_mode("zh".into());
        let _ = picker.handle(&Cmd::PickerQuery("kon".into()), &ui, &mut ctl);
        picker.sync_configured(&ui, &ctl);
        assert!(
            ui.get_picker_items().row_data(0).unwrap().configured,
            "已配置角标应同步"
        );
        let _ = picker.handle(&Cmd::PickerConfirm, &ui, &mut ctl);

        let rows = apps_rows(&ctl);
        assert_eq!(rows.len(), 1, "重复选择同一应用不应新增行");
        assert_eq!(rows[0][1], "zh", "模式应被更新");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn picker_manual_wildcard_fallback_still_works() {
        let (cat, dir) = picker_catalog("wildcard");
        let mut ctl = picker_app("wildcard");
        let ui = picker_ui(&ctl);
        let mut picker = PickerState::with_catalog(cat);

        let _ = picker.handle(&Cmd::PickerQuery("code*".into()), &ui, &mut ctl);
        assert_eq!(
            ui.get_picker_items().row_count(),
            0,
            "通配符不应命中预置应用"
        );
        assert_eq!(
            picker.handle(&Cmd::PickerConfirm, &ui, &mut ctl),
            Some(true)
        );
        assert_eq!(
            apps_rows(&ctl),
            vec![vec!["code*".to_string(), "en".to_string()]]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
