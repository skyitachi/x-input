//! 候选窗布局与绘制：支持横排 / 竖排 / 网格三种形态，以及明暗两套配色。
//!
//! 形态划分对齐 fcitx5 的候选面板：横排单行条、竖排列表、网格多列。
//! 候选窗本身不是普通窗口：它必须通过 `zwp_input_popup_surface_v2` 挂到输入法上，
//! 由合成器负责贴着光标摆放。这里只负责"画多大、画什么"。

use crate::render::{argb, Canvas};

// 默认几何对齐 MSIME 候选卡片（CandidateChromeMetrics）：
// 4px 内边距、8px 项内留白、2px 项间距、1px 行间距、10px 圆角。
// 这些值只在 measure/paint 里用，两边一致就不会错位。
pub const PAD_X: i32 = 4;
pub const PAD_Y: i32 = 4;
pub const ITEM_PAD_X: i32 = 8;
pub const ITEM_GAP: i32 = 2;
pub const ROW_GAP: i32 = 1;
pub const RADIUS: i32 = 10;

/// 候选面板形态
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Layout {
    /// 单行横排，像一条贴边的横条（默认）
    Horizontal,
    /// 单列竖排，一候一行
    Vertical,
    /// 网格，多行多列
    Grid,
}

impl Layout {
    pub fn parse(s: &str) -> Option<Layout> {
        match s {
            "horizontal" | "h" | "bar" => Some(Layout::Horizontal),
            "vertical" | "v" | "list" => Some(Layout::Vertical),
            "grid" | "g" => Some(Layout::Grid),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Layout::Horizontal => "horizontal",
            Layout::Vertical => "vertical",
            Layout::Grid => "grid",
        }
    }
}

/// 候选窗样式：形态 + 网格列数 + 一套主题（颜色 + 度量）
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Style {
    pub layout: Layout,
    pub cols: usize,
    pub dark: bool,
    pub theme: crate::config::Theme,
}

impl Style {
    /// 度量取当前主题的
    #[inline]
    fn m(&self) -> &crate::config::Metrics {
        &self.theme.metrics
    }
}

/// 输入模式：只影响强调色，用来一眼分清中英态
///
/// 没加文字标记也没改布局——候选内容本身（汉字 vs 英文单词）已经能区分，
/// 这里只是把选中块换个色，零尺寸风险。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    Zh,
    En,
    /// 中英切换提示：只有一个标签，不带序号、不参与候选排版。
    /// 尺寸走 `measure_osd`，不能走 `measure`（后者会给每一项加「1. 」前缀）。
    Osd,
}

/// 外阴影在像素缓冲四周额外留出的逻辑像素包围带。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ShadowInsets {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl ShadowInsets {
    pub const ZERO: ShadowInsets = ShadowInsets {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
}

/// 统一渲染帧：候选窗与切换提示共用同一套字段，贯通所有前端。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CandidateFrame {
    /// 首行拼音（中文态取引擎 preedit，英文态取前缀补全串）
    pub preedit: String,
    /// 当前页候选（已按分页切片）
    pub cands: Vec<String>,
    /// 当前选中下标（页内下标）
    pub selected: usize,
    /// 当前页码（从 0 开始）
    pub page_index: usize,
    /// 总页数（至少 1）
    pub page_count: usize,
    pub has_prev: bool,
    pub has_next: bool,
    pub mode: Mode,
}

impl Default for CandidateFrame {
    fn default() -> Self {
        CandidateFrame {
            preedit: String::new(),
            cands: Vec::new(),
            selected: 0,
            page_index: 0,
            page_count: 1,
            has_prev: false,
            has_next: false,
            mode: Mode::Zh,
        }
    }
}

impl CandidateFrame {
    /// 切换提示帧：只有一个标签，不分页。
    pub fn osd(label: &str) -> CandidateFrame {
        CandidateFrame {
            cands: vec![label.to_string()],
            mode: Mode::Osd,
            ..CandidateFrame::default()
        }
    }
}

impl Default for Style {
    fn default() -> Self {
        Style {
            layout: Layout::Horizontal,
            cols: 3,
            dark: false,
            theme: crate::config::Theme::plasma_light(),
        }
    }
}

impl Style {
    /// 一次最多显示多少条：横排省地方，竖排/网格可以多给几条
    pub fn max_items(&self) -> usize {
        match self.layout {
            Layout::Horizontal => 6,
            Layout::Vertical => 9,
            Layout::Grid => (self.cols.max(1) * 3).clamp(3, 9),
        }
    }
}

/// 主题全部色槽，均为预乘 ARGB8888。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Colors {
    /// 卡片底色
    pub bg: u32,
    /// 1px 细描边
    pub border: u32,
    /// 未选中候选正文
    pub text: u32,
    /// 未选中候选序号（独立次要色）
    pub number: u32,
    /// 主题强调色（光标、拼音默认色、竖条默认色）
    pub accent: u32,
    /// 选中项填充底（可为实心或半透明强调色）
    pub sel_bg: u32,
    /// 选中项正文
    pub sel_text: u32,
    /// 选中项序号
    pub sel_number: u32,
    /// 首行拼音文字色（默认等于 accent）
    pub preedit: u32,
    /// 首行光标竖线色（默认等于 accent）
    pub preedit_caret: u32,
    /// 选中项左侧 3px 竖条色（默认等于 accent）
    pub selected_bar: u32,
}

/// KDE Plasma Breeze 明暗两套基准配色（`plasma` 浅/深）。
pub fn colors(dark: bool) -> Colors {
    if dark {
        Colors {
            bg: argb(250, 0x2A, 0x2E, 0x32),
            border: argb(46, 0xFC, 0xFC, 0xFC),
            text: argb(255, 0xEF, 0xF0, 0xF1),
            number: argb(255, 0xA1, 0xA9, 0xB1),
            accent: argb(255, 0x3D, 0xAE, 0xE9),
            sel_bg: argb(255, 0x29, 0x80, 0xB9),
            sel_text: argb(255, 255, 255, 255),
            sel_number: argb(214, 255, 255, 255),
            preedit: argb(255, 0x3D, 0xAE, 0xE9),
            preedit_caret: argb(255, 0x3D, 0xAE, 0xE9),
            selected_bar: argb(255, 0x3D, 0xAE, 0xE9),
        }
    } else {
        Colors {
            bg: argb(250, 0xFC, 0xFC, 0xFC),
            border: argb(56, 0x23, 0x26, 0x29),
            text: argb(255, 0x23, 0x26, 0x29),
            number: argb(255, 0x70, 0x7D, 0x8A),
            accent: argb(255, 0x29, 0x80, 0xB9),
            sel_bg: argb(255, 0x29, 0x80, 0xB9),
            sel_text: argb(255, 255, 255, 255),
            sel_number: argb(214, 255, 255, 255),
            preedit: argb(255, 0x29, 0x80, 0xB9),
            preedit_caret: argb(255, 0x3D, 0xAE, 0xE9),
            selected_bar: argb(255, 0x3D, 0xAE, 0xE9),
        }
    }
}

/// 候选项文字：横排/竖排带序号点，网格用紧凑的「序号 空格 词」
pub fn label(idx: usize, cand: &str, with_dot: bool) -> String {
    if with_dot {
        format!("{}. {cand}", idx + 1)
    } else {
        format!("{} {cand}", idx + 1)
    }
}

/// 行高：文字行高 + 高亮块上下外扩。`hl_pad_y` 为默认值 1 时结果等于文字行高，
/// 保证不配置任何东西时渲染与旧版本逐字节一致。
fn row_h(c: &Canvas, style: &Style) -> i32 {
    let extra = (style.m().hl_pad_y - 1).max(0) * 2;
    c.line_height() + extra
}

/// 计算候选窗尺寸
pub fn measure(c: &Canvas, cands: &[String], style: &Style) -> (i32, i32) {
    let lh = c.line_height();
    let rh = row_h(c, style);
    let m = style.m();
    let n = cands.len() as i32;
    if n == 0 {
        return (0, 0);
    }

    match style.layout {
        Layout::Horizontal => {
            let mut width = m.pad_x * 2;
            for (i, cand) in cands.iter().enumerate() {
                width += c.text_width(&label(i, cand, true)) + m.item_pad_x * 2;
                if i > 0 {
                    width += m.item_gap;
                }
            }
            // 高亮块比文字行高时，面板要跟着长高，否则选中块会被裁掉
            let h = (lh + m.pad_y * 2).max(lh + m.hl_pad_y * 2);
            (width, h)
        }
        Layout::Vertical => {
            let mut item_w = 0;
            for (i, cand) in cands.iter().enumerate() {
                item_w = item_w.max(c.text_width(&label(i, cand, true)) + m.item_pad_x * 2);
            }
            (
                item_w + m.pad_x * 2,
                n * rh + (n - 1) * m.row_gap + m.pad_y * 2,
            )
        }
        Layout::Grid => {
            let cols = (style.cols.max(1) as i32).min(n);
            let rows = (n + cols - 1) / cols;
            let mut cell_w = 0;
            for (i, cand) in cands.iter().enumerate() {
                cell_w = cell_w.max(c.text_width(&label(i, cand, false)) + m.item_pad_x * 2);
            }
            (
                cell_w * cols + m.item_gap * (cols - 1) + m.pad_x * 2,
                rows * rh + (rows - 1) * m.row_gap + m.pad_y * 2,
            )
        }
    }
}

/// 切换提示的尺寸：只有一个标签，不含序号，所以不能复用 `measure`。
///
/// 取「内边距 + 项内边距」两层，让胶囊看起来不像被裁过的方块；
/// 高度与候选窗单行一致，切换提示不会比候选条更抢眼。
pub fn measure_osd(c: &Canvas, text: &str, style: &Style) -> (i32, i32) {
    let m = style.m();
    (
        c.text_width(text) + (m.pad_x + m.item_pad_x) * 2,
        c.line_height() + m.pad_y * 2,
    )
}

/// 把候选窗画进画布；画布尺寸必须与 measure 的结果一致
pub fn paint(c: &mut Canvas, cands: &[String], style: &Style, mode: Mode) {
    let m = *style.m();
    let lh = c.line_height();

    // 切换提示：深色小胶囊 + 居中的单标签。
    // 用「反色」而不是主题底色，是为了让它一眼能和候选条区分开——
    // 候选条是浅底黑字，提示是深底浅字，不会误认为「有个候选叫 EN」。
    if mode == Mode::Osd {
        let (bg, fg) = if style.theme.dark {
            (argb(255, 240, 241, 245), argb(255, 24, 25, 30))
        } else {
            (argb(255, 32, 33, 37), argb(255, 250, 250, 252))
        };
        c.clear(0);
        c.round_rect(0, 0, c.w, c.h, m.radius, bg);
        let text = cands.first().map(String::as_str).unwrap_or("");
        let tw = c.text_width(text);
        c.text((c.w - tw) / 2, (c.h - lh) / 2, text, fg);
        return;
    }

    let mut col = style.theme.colors;
    if mode == Mode::En {
        // 青色：英文态标识。只换强调/选中块颜色，不动任何尺寸计算
        let teal = if style.theme.dark {
            argb(255, 20, 160, 133)
        } else {
            argb(255, 13, 148, 136)
        };
        col.accent = teal;
        col.sel_bg = teal;
        col.preedit = teal;
        col.preedit_caret = teal;
        col.selected_bar = teal;
    }
    let rh = row_h(c, style);
    let text_pad = (rh - lh) / 2; // 高亮块外扩后文字要居中
    c.clear(0);

    // 底 + 描边（border_w 可为 0，此时只画底）
    if m.border_w > 0 {
        c.round_rect(0, 0, c.w, c.h, m.radius, col.border);
        let r = (m.radius - m.border_w).max(0);
        c.round_rect(
            m.border_w,
            m.border_w,
            c.w - m.border_w * 2,
            c.h - m.border_w * 2,
            r,
            col.bg,
        );
    } else {
        c.round_rect(0, 0, c.w, c.h, m.radius, col.bg);
    }

    // 选中项用 sel_bg 圆角高亮块；序号与正文分别走 number / text 色槽
    let item = |c: &mut Canvas,
                x: i32,
                y: i32,
                w: i32,
                idx: usize,
                cand: &str,
                with_dot: bool,
                sel: bool| {
        if sel {
            c.round_rect(
                x,
                y - m.hl_pad_y,
                w,
                lh + m.hl_pad_y * 2,
                m.hl_radius,
                col.sel_bg,
            );
        }
        let (text_color, num_color) = if sel {
            (col.sel_text, col.sel_number)
        } else {
            (col.text, col.number)
        };
        let num = if with_dot {
            format!("{}.", idx + 1)
        } else {
            format!("{}", idx + 1)
        };
        c.text(x + m.item_pad_x, y, &num, num_color);
        let tx = x + m.item_pad_x + c.text_width(&num) + c.text_width(" ");
        c.text(tx, y, cand, text_color);
    };

    match style.layout {
        Layout::Horizontal => {
            let mut x = m.pad_x;
            let y = m.pad_y + text_pad;
            for (i, cand) in cands.iter().enumerate() {
                let l = label(i, cand, true);
                let item_w = c.text_width(&l) + m.item_pad_x * 2;
                item(c, x, y, item_w, i, cand, true, i == 0);
                x += item_w + m.item_gap;
            }
        }
        Layout::Vertical => {
            let item_w = c.w - m.pad_x * 2;
            for (i, cand) in cands.iter().enumerate() {
                let y = m.pad_y + i as i32 * (rh + m.row_gap) + text_pad;
                item(c, m.pad_x, y, item_w, i, cand, true, i == 0);
            }
        }
        Layout::Grid => {
            let n = cands.len() as i32;
            let cols = (style.cols.max(1) as i32).min(n);
            let cell_w = (c.w - m.pad_x * 2 - m.item_gap * (cols - 1)) / cols;
            for (i, cand) in cands.iter().enumerate() {
                let i = i as i32;
                let x = m.pad_x + (i % cols) * (cell_w + m.item_gap);
                let y = m.pad_y + (i / cols) * (rh + m.row_gap) + text_pad;
                item(c, x, y, cell_w, i as usize, cand, false, i == 0);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cands() -> Vec<String> {
        vec![
            "你好".into(),
            "你号".into(),
            "呢好".into(),
            "妮好".into(),
            "泥壕".into(),
            "拟好".into(),
        ]
    }

    fn style(layout: Layout) -> Style {
        Style {
            layout,
            cols: 3,
            dark: false,
            ..Style::default()
        }
    }

    #[test]
    fn three_shapes_height_matches_rows() {
        let c = Canvas::new(1, 1);
        let lh = c.line_height();
        let v = cands();

        let sh = style(Layout::Horizontal);
        let (_, h) = measure(&c, &v, &sh);
        assert_eq!(h, lh + sh.theme.metrics.pad_y * 2);

        let sv = style(Layout::Vertical);
        let (_, h) = measure(&c, &v, &sv);
        assert_eq!(
            h,
            6 * lh + 5 * sv.theme.metrics.row_gap + sv.theme.metrics.pad_y * 2
        );

        let sg = style(Layout::Grid);
        let (_, h) = measure(&c, &v, &sg);
        assert_eq!(
            h,
            2 * lh + sg.theme.metrics.row_gap + sg.theme.metrics.pad_y * 2
        );
    }

    #[test]
    fn vertical_narrower_and_taller() {
        let c = Canvas::new(1, 1);
        let v = cands();
        let (hw, hh) = measure(&c, &v, &style(Layout::Horizontal));
        let (vw, vh) = measure(&c, &v, &style(Layout::Vertical));
        assert!(vw < hw, "竖排应当更窄: {vw} vs {hw}");
        assert!(vh > hh, "竖排应当更高: {vh} vs {hh}");
    }

    #[test]
    fn grid_cols_bounded_by_candidates() {
        let c = Canvas::new(1, 1);
        let two = vec!["你好".to_string(), "你号".to_string()];
        let s = Style {
            layout: Layout::Grid,
            cols: 5,
            dark: false,
            ..Style::default()
        };
        let (w, h) = measure(&c, &two, &s);
        // 只有 2 条时候选集不该按 5 列撑宽
        let (w2, _) = measure(
            &c,
            &two,
            &Style {
                layout: Layout::Grid,
                cols: 2,
                dark: false,
                ..Style::default()
            },
        );
        assert_eq!(w, w2);
        assert_eq!(h, c.line_height() + s.theme.metrics.pad_y * 2);
    }

    #[test]
    fn osd_is_a_small_chip() {
        let c = Canvas::new(1, 1);
        let s = style(Layout::Horizontal);
        let (w, h) = measure_osd(&c, "EN", &s);
        let (bw, bh) = measure(&c, &["你好".to_string()], &s);
        assert!(w > c.text_width("EN"), "宽度要容得下文字");
        assert_eq!(h, bh, "提示高度应与单行候选一致");
        assert!(w < bw, "提示应比带序号的候选窄: {w} vs {bw}");
    }

    #[test]
    fn draw_within_bounds_and_reusable() {
        for layout in [Layout::Horizontal, Layout::Vertical, Layout::Grid] {
            for dark in [false, true] {
                let s = Style {
                    layout,
                    cols: 3,
                    dark,
                    ..Style::default()
                };
                let v = cands();
                let probe = Canvas::new(1, 1);
                let (w, h) = measure(&probe, &v, &s);
                let mut c = Canvas::new(w, h);
                paint(&mut c, &v, &s, Mode::Zh);
                // 底板上应当已经有像素（bg 不是全透明）
                assert!(c.px.iter().any(|p| *p != 0), "{layout:?} 画了空画布");
            }
        }
    }

    #[test]
    fn english_accent_differs_but_size_same() {
        let s = Style::default();
        let v = vec!["help".to_string(), "held".to_string(), "hello".to_string()];
        let probe = Canvas::new(1, 1);
        let (w, h) = measure(&probe, &v, &s);

        let mut zh = Canvas::new(w, h);
        let mut en = Canvas::new(w, h);
        paint(&mut zh, &v, &s, Mode::Zh);
        paint(&mut en, &v, &s, Mode::En);

        assert_ne!(zh.px, en.px, "英文态应换强调色，否则分不出中英");
        // 模式只影响颜色，绝不能影响布局——否则切换时候选窗会跳位
        assert_eq!((w, h), measure(&probe, &v, &s));
    }

    #[test]
    fn visible_count_varies_by_shape() {
        assert_eq!(style(Layout::Horizontal).max_items(), 6);
        assert_eq!(style(Layout::Vertical).max_items(), 9);
        assert_eq!(
            Style {
                layout: Layout::Grid,
                cols: 3,
                dark: false,
                ..Style::default()
            }
            .max_items(),
            9
        );
        assert_eq!(
            Style {
                layout: Layout::Grid,
                cols: 9,
                dark: false,
                ..Style::default()
            }
            .max_items(),
            9
        );
        assert_eq!(
            Style {
                layout: Layout::Grid,
                cols: 2,
                dark: false,
                ..Style::default()
            }
            .max_items(),
            6
        );
    }

    #[test]
    fn paint_selected_uses_sel_bg_and_number_slots() {
        let v = vec!["你好".to_string()];
        let probe = Canvas::new(1, 1);
        let mut base = Style::default();
        base.theme.colors.sel_bg = argb(255, 200, 30, 40);
        let (w, h) = measure(&probe, &v, &base);
        let mut a = Canvas::new(w, h);
        paint(&mut a, &v, &base, Mode::Zh);
        // 选中块内、文字左侧的像素应就是 sel_bg（不透明，直接覆盖在底色上）
        let px = a.px[((PAD_Y + 1) * w + PAD_X + 3) as usize];
        assert_eq!(px, base.theme.colors.sel_bg, "选中块底色应取 sel_bg");

        // 未选中序号色变化必须影响输出
        let mut b_style = base.clone();
        b_style.theme.colors.number = argb(255, 255, 0, 255);
        let mut b = Canvas::new(w, h);
        paint(&mut b, &v, &b_style, Mode::Zh);
        // 第一项是选中项，用 sel_number；改 number 不应影响它
        assert_eq!(a.px, b.px);

        // 选中序号色变化必须影响输出
        let mut c_style = base.clone();
        c_style.theme.colors.sel_number = argb(255, 255, 0, 255);
        let mut c = Canvas::new(w, h);
        paint(&mut c, &v, &c_style, Mode::Zh);
        assert_ne!(a.px, c.px, "选中序号应使用 sel_number");
    }

    #[test]
    fn shape_name_roundtrip_parse() {
        for l in [Layout::Horizontal, Layout::Vertical, Layout::Grid] {
            assert_eq!(Layout::parse(l.name()), Some(l));
        }
        assert_eq!(Layout::parse("h"), Some(Layout::Horizontal));
        assert_eq!(Layout::parse("v"), Some(Layout::Vertical));
        assert_eq!(Layout::parse("g"), Some(Layout::Grid));
        assert_eq!(Layout::parse("xxx"), None);
    }
}
