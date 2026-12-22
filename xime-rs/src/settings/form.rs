//! UI 无关的表单中间表示（FormModel）。
//!
//! 这是「换 UI 框架」真正的接缝：`SettingsDoc`（数据）+ `schema`（结构）
//! 补齐成一份纯数据快照，视图只负责把这份快照画出来、把用户操作翻译成
//! `Action` 回传。Slint / GTK4 / Qt / Web 都只跟这一层打交道。
//!
//! 刻意不用「索引」定位控件：不同后端的控件树结构天然不同（GTK 有
//! AdwActionRow，Qt 有 FormLayout，Slint 有自绘列表），用字符串 id
//! 对齐才不会一换后端就对不上号。

use super::model::{id as field_id, SettingsDoc, Value};
use super::schema::{Group, Kind, GROUPS};

/// 运行时诊断值。这些不是配置，每次打开面板现算，所以由调用方采集后传进来，
/// FormModel 自己不去调 D-Bus / 读状态文件（那会让这一层变得没法单测）。
#[derive(Clone, Debug, Default)]
pub struct Diag {
    pub version: String,
    pub focus: String,
    pub hooks: String,
    pub config: String,
    pub memory: String,
    pub active_im: String,
}

/// 一项的当前值 + 该用哪种控件画。
#[derive(Clone, Debug, PartialEq)]
pub enum FieldValue {
    /// 布尔项（开/关）。渲染成两格分段控件，值与 `model` 的 Bool 对齐。
    Bool(bool),
    Number {
        value: i64,
        min: i64,
        max: i64,
        step: i64,
    },
    Text(String),
    Choice {
        value: String,
        /// `(取值, 显示名)`
        options: Vec<(String, String)>,
    },
    Table {
        columns: Vec<String>,
        hints: Vec<String>,
        rows: Vec<Vec<String>>,
    },
    ReadOnly(String),
}

pub struct FormField {
    pub id: String,
    pub label: String,
    pub help: String,
    pub value: FieldValue,
    /// `depends_on` 不满足时为 false。视图应当整行隐藏而不是置灰——
    /// 置灰会让用户以为「这里能改但现在不能」，而实际是「跟这个布局无关」。
    pub visible: bool,
}

pub struct FormAction {
    pub id: String,
    pub label: String,
    pub help: String,
}

pub struct FormGroup {
    pub id: String,
    pub title: String,
    pub subtitle: String,
    pub fields: Vec<FormField>,
    pub actions: Vec<FormAction>,
}

pub struct FormModel {
    pub groups: Vec<FormGroup>,
    pub dirty: bool,
    /// 上一次操作的结果，显示在底部状态条。成功给绿色，失败给红色。
    pub status: Option<Status>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Status {
    pub text: String,
    pub ok: bool,
}

/// 用户操作。视图产生、`mod.rs` 消费。
pub enum Action {
    Set { id: String, value: Value },
    Run { id: String },
}

impl FormModel {
    pub fn build(doc: &SettingsDoc, diag: &Diag) -> FormModel {
        let groups = GROUPS.iter().map(|g| build_group(g, doc, diag)).collect();
        FormModel {
            groups,
            dirty: doc.is_dirty(),
            status: None,
        }
    }

    /// 按 id 找一项。视图改值后要重画时用。
    pub fn field(&self, id: &str) -> Option<&FormField> {
        self.groups
            .iter()
            .flat_map(|g| g.fields.iter())
            .find(|f| f.id == id)
    }

    /// 重新求所有 `depends_on` 的可见性。某个值变了（比如布局从 grid 改成
    /// 横排）就要调一次，否则「列数」还会挂在那里。
    pub fn refresh_visibility(&mut self) {
        // 先把所有值收成一张表再算，避免边遍历边借用。
        let values: Vec<(String, String)> = self
            .groups
            .iter()
            .flat_map(|g| g.fields.iter())
            .map(|f| (f.id.clone(), choice_of(&f.value)))
            .collect();
        for g in &mut self.groups {
            let Some(schema_group) = GROUPS.iter().find(|s| s.id == g.id) else {
                continue;
            };
            for (field, def) in g.fields.iter_mut().zip(schema_group.fields.iter()) {
                field.visible = match def.depends_on {
                    None => true,
                    Some((other_id, want)) => values
                        .iter()
                        .find(|(id, _)| id == other_id)
                        .map(|(_, v)| v == want)
                        .unwrap_or(true),
                };
            }
        }
    }
}

fn choice_of(v: &FieldValue) -> String {
    match v {
        FieldValue::Choice { value, .. } => value.clone(),
        FieldValue::Text(s) => s.clone(),
        FieldValue::Bool(b) => if *b { "true" } else { "false" }.to_string(),
        FieldValue::Number { value, .. } => value.to_string(),
        _ => String::new(),
    }
}

fn build_group(g: &Group, doc: &SettingsDoc, diag: &Diag) -> FormGroup {
    let fields = g
        .fields
        .iter()
        .filter_map(|f| {
            let value = field_value(f, doc, diag)?;
            Some(FormField {
                id: f.id.to_string(),
                label: f.label.to_string(),
                help: f.help.to_string(),
                value,
                visible: true,
            })
        })
        .collect();
    let actions = g
        .actions
        .iter()
        .map(|a| FormAction {
            id: a.id.to_string(),
            label: a.label.to_string(),
            help: a.help.to_string(),
        })
        .collect();
    FormGroup {
        id: g.id.to_string(),
        title: g.title.to_string(),
        subtitle: g.subtitle.to_string(),
        fields,
        actions,
    }
}

fn field_value(f: &super::schema::Field, doc: &SettingsDoc, diag: &Diag) -> Option<FieldValue> {
    // 诊断项不是配置，直接从 Diag 取
    let runtime = match f.id {
        field_id::DIAG_VERSION => Some(diag.version.clone()),
        field_id::DIAG_FOCUS => Some(diag.focus.clone()),
        field_id::DIAG_HOOKS => Some(diag.hooks.clone()),
        field_id::DIAG_CONFIG => Some(diag.config.clone()),
        field_id::DIAG_MEMORY => Some(diag.memory.clone()),
        field_id::DIAG_ACTIVE_IM => Some(diag.active_im.clone()),
        _ => None,
    };
    if let Some(text) = runtime {
        return Some(FieldValue::ReadOnly(text));
    }

    let cur = doc.get(f.id)?;
    Some(match &f.kind {
        Kind::Choice(options) => FieldValue::Choice {
            value: cur.as_str().to_string(),
            options: options
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
        },
        Kind::Number { min, max, step } => FieldValue::Number {
            value: cur.as_int(),
            min: *min,
            max: *max,
            step: *step,
        },
        Kind::Text => FieldValue::Text(cur.as_str().to_string()),
        Kind::Bool => FieldValue::Bool(cur.as_bool()),
        Kind::Table { columns, hints } => FieldValue::Table {
            columns: columns.iter().map(|s| s.to_string()).collect(),
            hints: hints.iter().map(|s| s.to_string()).collect(),
            rows: cur.as_table().to_vec(),
        },
        Kind::ReadOnly => FieldValue::ReadOnly(cur.as_str().to_string()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Settings;

    fn doc_with(settings: Settings) -> SettingsDoc {
        // 不落盘：借 load() 造一个，再把 settings 换掉。baseline 一起换，
        // 这样 is_dirty 仍然是 false。
        let mut d = SettingsDoc::load();
        d.settings = settings.clone();
        d.revert();
        d.settings = settings;
        d
    }

    #[test]
    fn groups_match_schema_order() {
        let doc = doc_with(Settings::default());
        let form = FormModel::build(&doc, &Diag::default());
        assert_eq!(form.groups.len(), GROUPS.len());
        assert_eq!(form.groups[0].id, "im");
        assert_eq!(form.groups[1].id, "appearance");
        assert_eq!(form.groups[2].id, "perapp");
    }

    #[test]
    fn cols_hidden_unless_grid() {
        let s = Settings {
            layout: crate::popup::Layout::Horizontal,
            ..Settings::default()
        };
        let doc = doc_with(s);
        let mut form = FormModel::build(&doc, &Diag::default());
        form.refresh_visibility();
        let cols = form.field(field_id::COLS).expect("没有列数这一项");
        assert!(!cols.visible, "横排时不该显示列数");

        let s = Settings {
            layout: crate::popup::Layout::Grid,
            ..Settings::default()
        };
        let doc = doc_with(s);
        let mut form = FormModel::build(&doc, &Diag::default());
        form.refresh_visibility();
        assert!(form.field(field_id::COLS).unwrap().visible);
    }

    #[test]
    fn app_table_reflects_settings() {
        let s = Settings {
            apps: vec![crate::config::AppRule {
                pattern: "konsole".into(),
                chinese: false,
            }],
            ..Settings::default()
        };
        let doc = doc_with(s);
        let form = FormModel::build(&doc, &Diag::default());
        let f = form.field(field_id::APPS).unwrap();
        match &f.value {
            FieldValue::Table { rows, .. } => {
                assert_eq!(rows.len(), 1);
                assert_eq!(rows[0], vec!["konsole".to_string(), "en".to_string()]);
            }
            other => panic!("应该是表格，实际 {:?}", other),
        }
    }

    #[test]
    fn diagnostics_come_from_diag_not_config() {
        let doc = doc_with(Settings::default());
        let diag = Diag {
            version: "9.9.9".into(),
            ..Default::default()
        };
        let form = FormModel::build(&doc, &diag);
        match &form.field(field_id::DIAG_VERSION).unwrap().value {
            FieldValue::ReadOnly(s) => assert_eq!(s, "9.9.9"),
            other => panic!("诊断项应当是只读文本，实际 {:?}", other),
        }
    }

    #[test]
    fn active_im_comes_from_diag() {
        let doc = doc_with(Settings::default());
        let diag = Diag {
            active_im: "xime（IBus）；fcitx5 已安装".into(),
            ..Default::default()
        };
        let form = FormModel::build(&doc, &diag);
        let f = form
            .field(field_id::DIAG_ACTIVE_IM)
            .expect("缺少当前输入法只读项");
        assert_eq!(f.label, "当前输入法");
        match &f.value {
            FieldValue::ReadOnly(s) => assert_eq!(s, "xime（IBus）；fcitx5 已安装"),
            other => panic!("当前输入法应当是只读文本，实际 {:?}", other),
        }
    }
}
