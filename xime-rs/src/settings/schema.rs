//! 设置的声明式描述：有哪些项、叫什么、受什么约束。
//!
//! 这里全是 `const` 数据，没有任何 UI 类型。视图后端拿到 `FormModel`
//! （见 `form.rs`）后自己决定怎么画：Slint 画成滚动列表，GTK 画成
//! AdwPreferencesGroup，Qt 画成 Kirigami FormLayout。换 UI 框架时
//! 这个文件一个字都不用改——这是「UI 可替换」能成立的前提。
//!
//! 每条文案都应该是给用户看的，不是给开发者看的：`help` 要能回答
//! 「这项改了会发生什么」，而不是复述选项名。

/// 一个设置项的控件形态与约束。
pub enum Kind {
    /// 下拉选择。元素是 `(取值, 显示名)`，取值既是写回 ini 的词，
    /// 也是 `SettingsDoc::set` 认的 id。
    Choice(&'static [(&'static str, &'static str)]),
    /// 整数，带范围与步长。
    Number { min: i64, max: i64, step: i64 },
    /// 开/关布尔项。视图层通常画成「开 / 关」两格分段控件。
    Bool,
    /// 单行文本。目前没有自由输入的项（主题名已经改成预设选择），
    /// 留着是为了加「自定义 CSS」「代理地址」这类项时不用扩枚举。
    #[allow(dead_code)]
    Text,
    /// 可增删行的表格。`columns` 是表头，`hints` 是每列的输入提示。
    Table {
        columns: &'static [&'static str],
        hints: &'static [&'static str],
    },
    /// 只读展示（版本号、当前焦点应用这类运行时信息）。
    ReadOnly,
}

pub struct Field {
    /// 与 `model::id` 里的常量一致
    pub id: &'static str,
    pub label: &'static str,
    pub help: &'static str,
    pub kind: Kind,
    /// 只有另一个项等于某值时才显示。例如列数只在网格布局下有意义。
    pub depends_on: Option<(&'static str, &'static str)>,
}

/// 分组里可以有一个动作按钮（清空记忆、装 hook 之类），不属于某一项的值。
pub struct Action {
    pub id: &'static str,
    pub label: &'static str,
    pub help: &'static str,
}

pub struct Group {
    pub id: &'static str,
    pub title: &'static str,
    pub subtitle: &'static str,
    pub fields: &'static [Field],
    pub actions: &'static [Action],
}

// 显示名要短。分段控件每格固定宽度，长了会溢出压到下一格上
// （第一版就踩了：「横排（贴边一条）」直接盖住了「竖排」）。
// 具体含义放 help 里说。
const LAYOUTS: &[(&str, &str)] = &[
    ("horizontal", "横排"),
    ("vertical", "竖排"),
    ("grid", "网格"),
];

// 2 套内置主题：KDE Plasma 与 Omarchy（system/light/dark 保留为兼容别名，不在设置页单列）。
// 外部 skin: / fcitx: 写法不在这里列，打开设置页时由 model 原样保留。
const THEMES: &[(&str, &str)] = &[("plasma", "KDE Plasma"), ("omarchy", "Omarchy")];

const BACKENDS: &[(&str, &str)] = &[
    ("auto", "自动"),
    ("layer", "layer"),
    ("x11", "X11"),
    ("client", "客户端"),
];

/// 输入法切换：放在第一个分组，打开设置页就能看到当前输入法并一键切换。
pub const INPUT_METHOD: Group = Group {
    id: "im",
    title: "输入法切换",
    subtitle: "当前输入法与一键切换（GNOME / KDE / wlroots 通用，无需终端命令）。",
    fields: &[Field {
        id: crate::settings::model::id::DIAG_ACTIVE_IM,
        label: "当前输入法",
        help: "按当前桌面会话实时检测：GNOME 看 org.freedesktop.IBus 的持有者与当前引擎，KDE/wlroots 看运行中的输入法进程；同时标注系统是否已安装 fcitx5。",
        kind: Kind::ReadOnly,
        depends_on: None,
    }],
    actions: &[
        Action {
            id: "action.switch-xime",
            label: "切换到 xime",
            help: "立即切换到 xime 输入法（GNOME/KDE/wlroots 通用，无需终端命令）",
        },
        Action {
            id: "action.switch-fcitx5",
            label: "切回 fcitx5",
            help: "停用 xime 并切回系统原有的 fcitx5 输入法",
        },
    ],
};

pub const APPEARANCE: Group = Group {
    id: "appearance",
    title: "候选窗外观",
    subtitle: "改完立刻生效，不用重启输入法。",
    fields: &[
        Field {
            id: crate::settings::model::id::LAYOUT,
            label: "布局",
            help: "横排是贴边一条，选词时左右移动；竖排一列；网格适合候选多的情况。",
            kind: Kind::Choice(LAYOUTS),
            depends_on: None,
        },
        Field {
            id: crate::settings::model::id::COLS,
            label: "列数",
            help: "只在网格布局下生效。1 列等于竖排，9 列会很挤。",
            kind: Kind::Number { min: 1, max: 9, step: 1 },
            depends_on: Some((crate::settings::model::id::LAYOUT, "grid")),
        },
        Field {
            id: crate::settings::model::id::THEME,
            label: "主题",
            help: "KDE Plasma 跟随桌面明暗与强调色（Breeze 风格）；Omarchy 适配 Hyprland / Tokyo Night（存在 Omarchy 配置时自动同步）。也可在 config.ini 写 skin:皮肤名 或 fcitx:主题名，设置页会原样保留。",
            kind: Kind::Choice(THEMES),
            depends_on: None,
        },
        Field {
            id: crate::settings::model::id::POPUP_BACKEND,
            label: "绘制方式",
            help: "自动＝先试 layer-shell、不行退 X11；layer＝只用 layer-shell；客户端＝不画候选窗，交回应用自绘。改了要重启输入法才对 DBus 前端生效。",
            kind: Kind::Choice(BACKENDS),
            depends_on: None,
        },
        Field {
            id: crate::settings::model::id::SHOW_HEADER,
            label: "首行拼音与页码",
            help: "开着时候选卡片顶部显示拼音首行和 1 / N 翻页指示；关闭只留候选列表。",
            kind: Kind::Bool,
            depends_on: None,
        },
        Field {
            id: crate::settings::model::id::SHOW_SELECTED_BAR,
            label: "选中竖条",
            help: "在选中候选的左侧画一条 3px 主题强调色竖条。",
            kind: Kind::Bool,
            depends_on: None,
        },
        Field {
            id: crate::settings::model::id::SHOW_SHADOW,
            label: "柔和阴影",
            help: "候选卡片与切换提示外围绘制柔和圆角外阴影；XIME_SHADOW=0 可临时关闭。",
            kind: Kind::Bool,
            depends_on: None,
        },
        Field {
            id: crate::settings::model::id::FONT_SIZE,
            label: "字号",
            help: "候选与首行拼音的字号（10–28 逻辑像素，默认 15）。",
            kind: Kind::Number { min: 10, max: 28, step: 1 },
            depends_on: None,
        },
    ],
    actions: &[],
};

pub const PER_APP: Group = Group {
    id: "perapp",
    title: "按应用分默认输入法",
    subtitle: "程序名支持尾通配：code* 命中所有以 code 开头的程序。精确名优先于通配。",
    fields: &[
        Field {
            id: crate::settings::model::id::APPS,
            label: "规则",
            help: "首次进入某个应用时用这里的默认值；之后用户在里面手动切过中英，结果会被记住并优先于这里的规则。",
            kind: Kind::Table {
                columns: &["程序名", "默认"],
                hints: &["如 konsole 或 code*", "zh / en"],
            },
            depends_on: None,
        },
        Field {
            id: crate::settings::model::id::DIAG_MEMORY,
            label: "已记住",
            help: "用户在各应用里手动切过之后记下的状态。清空后回到上面的规则。",
            kind: Kind::ReadOnly,
            depends_on: None,
        },
    ],
    actions: &[Action {
        id: "action.clear-app-modes",
        label: "清空记住的状态",
        help: "只删「记住的手动切换」，不动上面的规则表。",
    }],
};

pub const DIAGNOSTICS: Group = Group {
    id: "diag",
    title: "诊断",
    subtitle: "排查用。只读，不会改动任何东西。",
    fields: &[
        Field {
            id: crate::settings::model::id::DIAG_VERSION,
            label: "版本",
            help: "",
            kind: Kind::ReadOnly,
            depends_on: None,
        },
        Field {
            id: crate::settings::model::id::DIAG_FOCUS,
            label: "当前焦点应用",
            help: "按应用分默认输入法靠这个名字匹配。这里是空的，说明当前桌面还没把应用名报上来。",
            kind: Kind::ReadOnly,
            depends_on: None,
        },
        Field {
            id: crate::settings::model::id::DIAG_HOOKS,
            label: "桌面组件",
            help: "KDE 用 KWin 脚本、GNOME 用 Shell 扩展把焦点应用名推给 xime。",
            kind: Kind::ReadOnly,
            depends_on: None,
        },
        Field {
            id: crate::settings::model::id::DIAG_CONFIG,
            label: "配置文件",
            help: "",
            kind: Kind::ReadOnly,
            depends_on: None,
        },
    ],
    actions: &[],
};

/// 全部页签，按显示顺序。
pub const GROUPS: &[&Group] = &[&INPUT_METHOD, &APPEARANCE, &PER_APP, &DIAGNOSTICS];
