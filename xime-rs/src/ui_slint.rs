//! Slint 候选窗：Slint 负责布局与光栅，像素交给 wl_shm。
//!
//! 为什么不用 Slint 的 winit/femtovg 后端：Wayland 下候选窗必须挂在
//! `zwp_input_popup_surface_v2` 上，位置由合成器贴合光标决定；普通
//! `xdg_toplevel` 既不能自己定位，也不该抢焦点。所以这里只取 Slint 的
//! 软件渲染器，把界面画进一块内存缓冲，再把内容区裁出来转成 ARGB8888
//! 交给现有的 popup surface。
//!
//! 尺寸的确定：MinimalSoftwareWindow 不会根据内容自动撑开，而 .slint 的
//! preferred-width 对含 for 循环的布局求值不可靠（实测会给出 22px 这种
//! 明显偏小的值）。因此改为渲染后扫描 alpha 通道求非透明内容的包围盒——
//! panel 是不透明的圆角矩形，包围盒就是它的范围。
//!
//! 画布大小按内容给：先用候选文本长度估个逻辑尺寸（只画这一小块），渲染完
//! 若包围盒贴到画布边缘，说明被裁了，就把该维度翻倍重画，最多几轮。
//!
//! 早先固定 1024×512 的画布有两个毛病：一是像素浪费（一条 404×38 的候选条
//! 只用到 3% 的面积，2 MiB 缓冲 vs 现在的 63 KiB）；二是 1024 逻辑像素是硬
//! 上限，长候选会被直接裁掉。注意省下的主要是「清屏 + alpha 扫描」这点开销
//! （百万级像素也就几百微秒），真正的大头是 Slint 的排版与字形光栅，与画布
//! 大小无关——所以这项改动换来的是正确性和内存，不是肉眼可见的延迟下降。
//!
//! 形态与主题：layout（横排/竖排/网格）、列数、颜色、度量都从 popup::Style
//! 映射进 .slint 的 Theme global 与组件属性，配置热重载时经 reload 重新写入。

use std::rc::Rc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::OnceLock;
use std::thread;
use std::time::Instant;

use slint::platform::software_renderer::{
    MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType,
};
use slint::platform::{Platform, WindowAdapter, WindowEvent};
use slint::{ComponentHandle, ModelRc, PhysicalSize, SharedString, VecModel};

use crate::popup::{CandidateFrame, Mode, ShadowInsets, Style};

slint::include_modules!();

/// 画布尺寸的上限（逻辑像素）。每次贴边增长最多翻倍，撞上限后就接受裁剪，
/// 只为防止异常输入（超长候选 / 巨量候选）把画布撑到 OOM。
const MAX_LOGICAL_W: f32 = 4096.0;
const MAX_LOGICAL_H: f32 = 2048.0;
/// 首次渲染的最小画布（逻辑像素）。比一条候选略小，宁可少画不可多画——
/// 少了只是多一轮重画，多了则是整块画布的白算。
const MIN_LOGICAL_W: f32 = 96.0;
const MIN_LOGICAL_H: f32 = 40.0;
/// 估小了之后的增长轮数上限（96 → 4096 只需 6 轮，给 8 足够）。
const MAX_GROW_PASSES: usize = 8;

/// 网格统一列宽（逻辑像素）。
///
/// Slint 不对外暴露文字测量，这里按字符类别估一个上限：CJK 取 1em、
/// ASCII 取 0.62em、彩色 emoji 取图片边长。宁可宽一两像素也不能窄——
/// 窄了 Slint 会把候选省略成「…」。宽度只影响格子大小，不影响别的。
fn grid_cell_w(
    cands: &[String],
    item_pad_x: f32,
    font_size: f32,
    with_dot: bool,
    show_selected_bar: bool,
) -> f32 {
    // 序号字号 = max(10px, font-size * 0.8)；默认无点「1」，开启后「1.」
    let num_font = (font_size * 0.8).max(10.0);
    let num_w = num_font * 0.62 * if with_dot { 2.0 } else { 1.0 };
    // 选中竖条占位时序号前多让 6px，等宽格子要按最宽（选中态）预留
    let bar_w = if show_selected_bar { 6.0 } else { 0.0 };
    let emoji_w = font_size + 4.0;
    let mut widest: f32 = 0.0;
    for cand in cands {
        // 左右内边距 + 序号 + Chip 内 HorizontalLayout 的 4px 间距 + 竖条留白
        let mut w = item_pad_x * 2.0 + num_w + 4.0 + bar_w;
        for ch in cand.chars() {
            if ch == '\u{FE0F}' || ch == '\u{FE0E}' {
                continue; // 变体选择符零宽
            }
            let cp = ch as u32;
            if crate::emoji_vec::has(cp) || crate::emoji::Glyphs::get().lookup(cp).is_some() {
                w += emoji_w;
            } else if cp < 0x2E80 {
                w += font_size * 0.62;
            } else {
                w += font_size;
            }
        }
        widest = widest.max(w);
    }
    (widest + 1.0).ceil()
}

/// 粗略估算一段文字的宽度（逻辑像素）：ASCII 0.62em、CJK 1em、emoji 按图片边长。
fn estimate_text_w(text: &str, font_size: f32, emoji_w: f32) -> f32 {
    text.chars()
        .map(|ch| {
            let cp = ch as u32;
            if crate::emoji_vec::has(cp) || crate::emoji::Glyphs::get().lookup(cp).is_some() {
                emoji_w
            } else if ch.is_ascii() {
                font_size * 0.62
            } else {
                font_size
            }
        })
        .sum()
}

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

/// 预乘 ARGB8888 整体按 f/255 缩放 alpha 与 RGB（保持预乘一致性）。
fn dim_alpha(pm: u32, f: u32) -> u32 {
    let a = ((pm >> 24) & 0xFF) * f / 255;
    let r = ((pm >> 16) & 0xFF) * f / 255;
    let g = ((pm >> 8) & 0xFF) * f / 255;
    let b = (pm & 0xFF) * f / 255;
    (a << 24) | (r << 16) | (g << 8) | b
}

/// 预乘 ARGB8888 按不透明度百分比缩放（仅用于卡片底色与描边）。
fn apply_opacity(pm: u32, opacity: u8) -> u32 {
    let f = (opacity.clamp(0, 100) as u32) * 255 / 100;
    dim_alpha(pm, f)
}

/// 外阴影参数（几何按逻辑像素给出）。
#[derive(Clone, Copy, Debug)]
pub struct ShadowParams {
    pub left: i32,
    pub right: i32,
    pub top: i32,
    pub bottom: i32,
    /// 阴影整体向下偏移（逻辑像素）
    pub offset_y: f32,
    /// 高斯模糊标准差（逻辑像素）
    pub sigma: f32,
    /// 阴影最大不透明度（0..=1）
    pub alpha: f32,
    /// 卡片圆角半径（逻辑像素）
    pub radius: i32,
}

/// 候选窗默认外阴影：left=10, right=10, top=6, bottom=14, offset_y=4, sigma=4.5, alpha=0.20。
pub const CARD_SHADOW: ShadowParams = ShadowParams {
    left: 10,
    right: 10,
    top: 6,
    bottom: 14,
    offset_y: 4.0,
    sigma: 4.5,
    alpha: 0.20,
    radius: 10,
};

/// OSD 默认外阴影：left=8, right=8, top=6, bottom=10, offset_y=2, sigma=3, alpha=0.16。
pub const OSD_SHADOW: ShadowParams = ShadowParams {
    left: 8,
    right: 8,
    top: 6,
    bottom: 10,
    offset_y: 2.0,
    sigma: 3.0,
    alpha: 0.16,
    radius: 8,
};

/// 判断阴影是否需要绘制：主题开关 && 环境变量 `XIME_SHADOW` 未显式关闭。
fn shadow_enabled_with(show_shadow: bool, env: Option<&str>) -> bool {
    let env_off = matches!(
        env.map(|s| s.trim().to_ascii_lowercase()).as_deref(),
        Some("0" | "false" | "off" | "no")
    );
    show_shadow && !env_off
}

/// 7 阶 Abramowitz & Stegun `erfc` 近似（精度 < 1.5e-7，零额外依赖）。
fn erfc_approx(x: f32) -> f32 {
    let z = x.abs();
    let t = 1.0 / (1.0 + 0.5 * z);
    let poly = ((((((((0.17087277 * t - 0.82215223) * t + 1.488_515_9) * t - 1.135_204) * t
        + 0.27886807)
        * t
        - 0.18628806)
        * t
        + 0.09678418)
        * t
        + 0.37409196)
        * t
        + 1.000_023_7)
        * t
        - 1.265_512_2;
    let ans = t * (-z * z + poly).exp();
    if x >= 0.0 {
        ans
    } else {
        2.0 - ans
    }
}

/// 圆角矩形有符号距离（负值在内部，0 在边界）。
fn sdf_round_rect(
    px: f32,
    py: f32,
    cx: f32,
    cy: f32,
    half_w: f32,
    half_h: f32,
    radius: f32,
) -> f32 {
    let r = radius.clamp(0.0, half_w.min(half_h));
    let qx = (px - cx).abs() - (half_w - r);
    let qy = (py - cy).abs() - (half_h - r);
    let ax = qx.max(0.0);
    let ay = qy.max(0.0);
    let outside = (ax * ax + ay * ay).sqrt();
    let inside = qx.max(qy).min(0.0);
    outside + inside - r
}

/// 给预乘 ARGB8888 卡片像素合成解析圆角 SDF 高斯外阴影。
///
/// 返回 `(out_w, out_h, out_pixels, ShadowInsets)`；`insets` 为逻辑像素。
/// `enabled=false` 时零开销原样返回并给出 `ShadowInsets::ZERO`。
pub fn apply_card_shadow(
    pixels: &[u32],
    w: i32,
    h: i32,
    scale: f32,
    params: &ShadowParams,
    enabled: bool,
) -> (i32, i32, Vec<u32>, ShadowInsets) {
    if !enabled || w <= 0 || h <= 0 || pixels.len() < (w * h) as usize {
        return (w, h, pixels.to_vec(), ShadowInsets::ZERO);
    }
    let scale = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    };
    let sx = |v: i32| ((v.max(0) as f32) * scale).round() as i32;
    let (il, ir, it, ib) = (
        sx(params.left),
        sx(params.right),
        sx(params.top),
        sx(params.bottom),
    );
    if il == 0 && ir == 0 && it == 0 && ib == 0 {
        return (w, h, pixels.to_vec(), ShadowInsets::ZERO);
    }
    let out_w = w + il + ir;
    let out_h = h + it + ib;
    let mut out = vec![0u32; (out_w * out_h) as usize];

    let wf = w as f32;
    let hf = h as f32;
    let card_cx = il as f32 + wf * 0.5;
    let card_cy = it as f32 + hf * 0.5;
    let off_y = params.offset_y * scale;
    let shadow_cy = card_cy + off_y;
    let r_px = (params.radius.max(0) as f32) * scale;
    let sigma = params.sigma.max(0.01) * scale;
    let inv_sigma_sqrt2 = 1.0 / (sigma * std::f32::consts::SQRT_2);
    let alpha = params.alpha.clamp(0.0, 1.0);

    for oy in 0..out_h {
        let py = oy as f32 + 0.5;
        let cy = oy - it;
        for ox in 0..out_w {
            let cx = ox - il;
            let src = if cx >= 0 && cx < w && cy >= 0 && cy < h {
                pixels[(cy * w + cx) as usize]
            } else {
                0
            };
            // 快速跳过卡片内部：直接保留源码像素，不参与阴影计算
            if cx >= 0 && cx < w && cy >= 0 && cy < h {
                let card_d = sdf_round_rect(
                    ox as f32 + 0.5,
                    py,
                    card_cx,
                    card_cy,
                    wf * 0.5,
                    hf * 0.5,
                    r_px,
                );
                if card_d < -0.75 {
                    out[(oy * out_w + ox) as usize] = src;
                    continue;
                }
            }
            let d = sdf_round_rect(
                ox as f32 + 0.5,
                py,
                card_cx,
                shadow_cy,
                wf * 0.5,
                hf * 0.5,
                r_px,
            );
            let a = alpha * 0.5 * erfc_approx(d * inv_sigma_sqrt2);
            let a_u = (a.clamp(0.0, 1.0) * 255.0).round() as u32;
            let idx = (oy * out_w + ox) as usize;
            if a_u == 0 {
                out[idx] = src;
                continue;
            }
            if src == 0 {
                // 预乘黑色阴影：rgb 为 0，alpha 为覆盖度
                out[idx] = a_u << 24;
                continue;
            }
            // 预乘 source-over：源像素盖在黑色阴影上，rgb 不变，alpha 叠加
            let sa = (src >> 24) & 0xFF;
            let oa = (sa + a_u * (255 - sa) / 255).min(255);
            out[idx] = (src & 0x00FF_FFFF) | (oa << 24);
        }
    }
    let insets = ShadowInsets {
        left: params.left,
        top: params.top,
        right: params.right,
        bottom: params.bottom,
    };
    (out_w, out_h, out, insets)
}

/// 把「卡片左上角目标位置」换算成带阴影缓冲的窗口左上角（逻辑像素）。
pub fn shadow_window_pos(card_x: i32, card_y: i32, insets: ShadowInsets) -> (i32, i32) {
    (card_x - insets.left, card_y - insets.top)
}

/// 物理像素坐标版本（X11 窗口位置按物理像素摆放）。
pub fn shadow_window_pos_scaled(
    card_x: i32,
    card_y: i32,
    insets: ShadowInsets,
    scale: f32,
) -> (i32, i32) {
    let scale = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    };
    let sx = (insets.left as f32 * scale).round() as i32;
    let sy = (insets.top as f32 * scale).round() as i32;
    (card_x - sx, card_y - sy)
}

/// 预乘 ARGB8888（config 内部表示）→ Slint 颜色（反预乘回直通 alpha）。
fn to_slint_color(pm: u32) -> slint::Color {
    let a = (pm >> 24) & 0xFF;
    let un = |v: u32| (v * 255).checked_div(a).unwrap_or(0).min(255);
    slint::Color::from_argb_u8(
        a as u8,
        un((pm >> 16) & 0xFF) as u8,
        un((pm >> 8) & 0xFF) as u8,
        un(pm & 0xFF) as u8,
    )
}

/// 取一个 emoji 的彩色位图，转成 Slint 的 Image（RGBA，非预乘）。
///
/// Slint 的软件渲染器只认轮廓字体，彩色的 CBDT 位图交给它只会描出黑色外形，
/// 所以这里直接把自带图集里的像素搬进 Image，由 .slint 按段当图片画。
///
/// `px` 是**物理像素**边长（逻辑尺寸 × scale）。图集一格 24px，按目标像素做
/// 双线性重采样：Slint 对图片的缩放是最近邻，直接用 24px 源在 2x 屏上放大
/// 会呈现明显的方块，先在这里算好就能按 1:1 贴图。
fn emoji_image(ch: char, px: i32) -> Option<slint::Image> {
    // 矢量优先：COLRv0 轮廓按「逻辑尺寸 × scale」现算，任意 DPI 都是原生清晰度
    if crate::emoji_vec::has(ch as u32) {
        if let Some(r) = crate::emoji_vec::render(ch as u32, px) {
            let n = r.w as u32;
            let mut buf = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::new(n, n);
            let dst = buf.make_mut_bytes();
            for (i, p) in r.argb.iter().enumerate() {
                let a = p >> 24;
                if a == 0 {
                    continue;
                }
                let un = |v: u32| ((v * 255 / a).min(255)) as u8;
                let o = i * 4;
                dst[o] = un((p >> 16) & 0xFF);
                dst[o + 1] = un((p >> 8) & 0xFF);
                dst[o + 2] = un(p & 0xFF);
                dst[o + 3] = a as u8;
            }
            return Some(slint::Image::from_rgba8(buf));
        }
    }

    // 回退：CBDT 位图图集（矢量表缺这个码点时）
    let g = crate::emoji::Glyphs::get();
    let (cell, _) = g.lookup(ch as u32)?;
    let n = px.clamp(1, 256) as u32;
    let mut buf = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::new(n, n);
    let dst = buf.make_mut_bytes();
    let step = g.cell as f32 / n as f32;

    for y in 0..n as i32 {
        // 采样点取像素中心，避免整体偏移半个源像素
        let fy = (y as f32 + 0.5) * step - 0.5;
        for x in 0..n as i32 {
            let fx = (x as f32 + 0.5) * step - 0.5;
            let p = g.bilerp(cell, fx, fy);
            let a = (p >> 24) & 0xFF;
            if a == 0 {
                continue; // 缓冲初始就是全 0
            }
            let un = |v: u32| ((v * 255 / a).min(255)) as u8;
            let i = ((y as u32 * n + x as u32) * 4) as usize;
            dst[i] = un((p >> 16) & 0xFF);
            dst[i + 1] = un((p >> 8) & 0xFF);
            dst[i + 2] = un(p & 0xFF);
            dst[i + 3] = a as u8;
        }
    }
    Some(slint::Image::from_rgba8(buf))
}

/// 把一条候选切成若干段：连续的普通字符合成一个文本段，emoji 各自成图片段。
/// 绝大多数候选不含 emoji，结果就是「一个文本段」，与改造前完全一样。
///
/// 变体选择符（VS16/VS15）不参与分段：它只影响客户端选彩色还是文字表现，
/// Slint 没有它的字形，塞进文本段会渲染成一个豆腐块。
fn segments_of(text: &str, px: i32) -> ModelRc<Seg> {
    let mut segs: Vec<Seg> = Vec::new();
    let mut run = String::new();

    fn flush(run: &mut String, segs: &mut Vec<Seg>) {
        if run.is_empty() {
            return;
        }
        segs.push(Seg {
            text: SharedString::from(run.as_str()),
            icon: Default::default(),
            is_icon: false,
        });
        run.clear();
    }

    for ch in text.chars() {
        if ch == crate::emoji::VS16 || ch == crate::emoji::VS15 {
            continue;
        }
        match emoji_image(ch, px) {
            Some(img) => {
                flush(&mut run, &mut segs);
                segs.push(Seg {
                    text: SharedString::default(),
                    icon: img,
                    is_icon: true,
                });
            }
            None => run.push(ch),
        }
    }
    flush(&mut run, &mut segs);
    ModelRc::from(Rc::new(VecModel::from(segs)))
}

/// popup::Layout → Slint 生成的 Layout 枚举
fn to_slint_layout(l: crate::popup::Layout) -> Layout {
    match l {
        crate::popup::Layout::Horizontal => Layout::Horizontal,
        crate::popup::Layout::Vertical => Layout::Vertical,
        crate::popup::Layout::Grid => Layout::Grid,
    }
}

/// 把主题颜色/度量写进 Slint 的 Theme global，把形态/列数写进组件。
fn write_style(ui: &CandidateBar, style: &Style, layout: Layout, cols: i32) {
    let c = &style.theme.colors;
    let m = &style.theme.metrics;
    let theme = ui.global::<Theme>();
    // opacity 只作用于卡片底色与描边，不淡化文字与选中块
    theme.set_bg(to_slint_color(apply_opacity(c.bg, m.opacity)));
    theme.set_border(to_slint_color(apply_opacity(c.border, m.opacity)));
    theme.set_text(to_slint_color(c.text));
    theme.set_number(to_slint_color(c.number));
    theme.set_accent(to_slint_color(c.accent));
    theme.set_sel_bg(to_slint_color(c.sel_bg));
    theme.set_sel_text(to_slint_color(c.sel_text));
    theme.set_sel_number(to_slint_color(c.sel_number));
    theme.set_preedit_color(to_slint_color(c.preedit));
    theme.set_caret_color(to_slint_color(c.preedit_caret));
    theme.set_sel_bar_color(to_slint_color(c.selected_bar));
    // 翻页箭头：文字色 45% 弱化；不可用方向再压到 40%，仍有明暗自适应
    theme.set_arrow(to_slint_color(dim_alpha(c.text, 115)));
    theme.set_arrow_disabled(to_slint_color(dim_alpha(c.text, 102)));

    theme.set_radius(m.radius as f32);
    theme.set_hl_radius(m.hl_radius as f32);
    theme.set_pad_x(m.pad_x as f32);
    theme.set_pad_y(m.pad_y as f32);
    theme.set_item_pad_x(m.item_pad_x as f32);
    theme.set_item_gap(m.item_gap as f32);
    theme.set_row_gap(m.row_gap as f32);
    theme.set_font_size(m.font_size as f32);
    // 行高按字号自适应：15px 字号 → 27px，上下各约 6px 留白
    theme.set_row_height((m.font_size + 12).max(1) as f32);
    theme.set_border_w(m.border_w as f32);
    theme.set_min_width(m.min_width.max(0) as f32);
    theme.set_show_selected_bar(m.show_selected_bar);
    theme.set_with_dot(m.number_with_dot);
    theme.set_show_header(m.show_header);
    theme.set_show_preedit(m.show_preedit);
    theme.set_show_page_number(m.show_page_number);

    ui.set_layout(layout);
    ui.set_cols(cols);
}

pub struct SlintUi {
    window: Rc<MinimalSoftwareWindow>,
    ui: CandidateBar,
    /// 当前缩放因子（逻辑像素 → 物理像素）
    scale: f32,
    /// 当前物理画布尺寸（按内容估算，见 render 的增长逻辑）；0 表示尚未分配
    canvas_w: i32,
    canvas_h: i32,
    /// 大画布的渲染缓冲（预乘 RGBA8），按物理像素分配
    buf: Vec<PremultipliedRgbaColor>,
    /// 裁剪后的内容区，ARGB8888，直接交给 wl_shm（物理像素）
    out: Vec<u32>,
    out_w: i32,
    out_h: i32,
    /// 当前形态与列数（render 时按它决定走一维还是二维模型）
    layout: Layout,
    cols: i32,
    /// 当前主题度量缓存（估算网格列宽与文案宽度时要用）
    item_pad_x: f32,
    font_size: f32,
    with_dot: bool,
    show_selected_bar: bool,
    show_shadow: bool,
    radius: i32,
}

impl SlintUi {
    /// 创建 UI。`set_platform` 是进程级单次操作，已有平台时返回 None。
    pub fn new(scale: f32, style: &Style) -> Option<SlintUi> {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        let platform = SlintPlatform {
            window: window.clone(),
            start: Instant::now(),
        };
        slint::platform::set_platform(Box::new(platform)).ok()?;

        let ui = CandidateBar::new().ok()?;
        ui.show().ok()?;

        let layout = to_slint_layout(style.layout);
        let cols = style.cols.max(1) as i32;
        write_style(&ui, style, layout, cols);

        let m = &style.theme.metrics;
        let mut sl = SlintUi {
            window,
            ui,
            // 设成 0.0 强制首次 set_scale 生效（包括 scale=1.0 的情况）
            scale: 0.0,
            // 0 表示画布未分配，首次 render 时按内容估算
            canvas_w: 0,
            canvas_h: 0,
            buf: Vec::new(),
            out: Vec::new(),
            out_w: 0,
            out_h: 0,
            layout,
            cols,
            item_pad_x: m.item_pad_x as f32,
            font_size: m.font_size as f32,
            with_dot: m.number_with_dot,
            show_selected_bar: m.show_selected_bar,
            show_shadow: m.show_shadow,
            radius: m.radius,
        };
        sl.set_scale(scale);
        Some(sl)
    }

    /// 配置热重载后同步形态/主题（颜色、度量、布局、列数都可能变）。
    pub fn reload(&mut self, style: &Style) {
        self.layout = to_slint_layout(style.layout);
        self.cols = style.cols.max(1) as i32;
        let m = &style.theme.metrics;
        self.item_pad_x = m.item_pad_x as f32;
        self.font_size = m.font_size as f32;
        self.with_dot = m.number_with_dot;
        self.show_selected_bar = m.show_selected_bar;
        self.show_shadow = m.show_shadow;
        self.radius = m.radius;
        write_style(&self.ui, style, self.layout, self.cols);
    }

    /// 设置缩放因子。通知 Slint 按逻辑像素布局，并丢弃旧画布待下次按需重建。
    /// scale 来自合成器（fractional scale / wl_output）或 XIME_SCALE 环境变量。
    pub fn set_scale(&mut self, scale: f32) {
        // 过滤非法值；1.0~4.0 之外的极端缩放在真实显示器上不出现，夹紧防止 OOM。
        let scale = if scale.is_finite() && scale > 0.0 {
            scale.clamp(0.5, 4.0)
        } else {
            1.0
        };
        if (scale - self.scale).abs() < 0.001 {
            return;
        }
        self.scale = scale;
        // 关键：告诉 Slint 逻辑像素→物理像素的换算。之后 set_size 传物理尺寸时，
        // Slint 会内部换算成逻辑尺寸布局，软件渲染器再按 scale 放大字体/间距。
        self.window
            .window()
            .dispatch_event(WindowEvent::ScaleFactorChanged {
                scale_factor: scale,
            });
        // 画布尺寸由内容决定，缩放变了只需让下一帧重新估算（清空即触发重建）。
        self.canvas_w = 0;
        self.canvas_h = 0;
        self.buf = Vec::new();
    }

    pub fn scale(&self) -> f32 {
        self.scale
    }

    /// 更新候选并渲染一帧，返回 `(物理宽, 物理高, ARGB8888 像素, 阴影逻辑留白)`。
    pub fn render_frame(&mut self, frame: &CandidateFrame) -> (i32, i32, Vec<u32>, ShadowInsets) {
        if frame.mode == Mode::Osd {
            let label = frame.cands.first().map(String::as_str).unwrap_or("");
            return self.render_osd(label);
        }
        // 候选和切换提示共用同一块 surface：形态必须显式复位，
        // 否则切回中文后第一批候选还顶着上一个「EN」的排版。
        self.ui.set_osd(false);
        self.ui.set_preedit(frame.preedit.as_str().into());
        self.ui.set_selected_index(frame.selected as i32);
        self.ui.set_page_index(frame.page_index as i32);
        self.ui.set_page_count(frame.page_count.max(1) as i32);
        self.ui.set_has_prev(frame.has_prev);
        self.ui.set_has_next(frame.has_next);
        // emoji 图片按物理像素生成：Slint 对图片缩放是最近邻，交给它放大 2x 会成块
        let emoji_px = ((self.font_size + 4.0) * self.scale).round().max(1.0) as i32;
        match self.layout {
            Layout::Horizontal | Layout::Vertical => {
                let model: Vec<ModelRc<Seg>> = frame
                    .cands
                    .iter()
                    .map(|s| segments_of(s, emoji_px))
                    .collect();
                self.ui
                    .set_candidates(ModelRc::from(Rc::new(VecModel::from(model))));
            }
            Layout::Grid => {
                // 列宽统一按本页最长的候选算，单元格等宽，列才会竖着对齐。
                self.ui.set_grid_cell_w(grid_cell_w(
                    &frame.cands,
                    self.item_pad_x,
                    self.font_size,
                    self.with_dot,
                    self.show_selected_bar,
                ));
                // 网格：按 cols 切成行，交给 .slint 里的嵌套 for 遍历。
                let cols = self.cols.max(1) as usize;
                let row_models: Vec<ModelRc<ModelRc<Seg>>> = frame
                    .cands
                    .chunks(cols)
                    .map(|row| {
                        let v: Vec<ModelRc<Seg>> =
                            row.iter().map(|s| segments_of(s, emoji_px)).collect();
                        ModelRc::from(Rc::new(VecModel::from(v)))
                    })
                    .collect();
                let outer: ModelRc<ModelRc<ModelRc<Seg>>> =
                    ModelRc::from(Rc::new(VecModel::from(row_models)));
                self.ui.set_rows(outer);
            }
        }

        // 画布按内容给：先估逻辑尺寸，渲染后若包围盒贴到边缘就说明被裁了，
        // 把该维度翻倍重画。绝大多数情况下第一轮就命中，只画实际内容那么大。
        let (lw, lh) = self.estimate(frame);
        let (cw, ch) = self.paint_until_fits(lw, lh);
        let enabled = shadow_enabled_with(
            self.show_shadow,
            std::env::var("XIME_SHADOW").ok().as_deref(),
        );
        let shadow = ShadowParams {
            radius: self.radius.max(0),
            ..CARD_SHADOW
        };
        self.finish_shadow(cw, ch, &shadow, enabled)
    }

    /// 渲染中英切换提示：卡片风徽章。
    pub fn render_osd(&mut self, label: &str) -> (i32, i32, Vec<u32>, ShadowInsets) {
        self.ui.set_osd(true);
        self.ui.set_osd_label(label.into());
        // 候选模型不更新：osd 分支与三个候选形态互斥，不会去读 candidates
        let (lw, lh) = self.estimate_osd(label);
        let (cw, ch) = self.paint_until_fits(lw, lh);
        let enabled = shadow_enabled_with(
            self.show_shadow,
            std::env::var("XIME_SHADOW").ok().as_deref(),
        );
        let shadow = ShadowParams {
            radius: self.radius.clamp(0, 8),
            ..OSD_SHADOW
        };
        self.finish_shadow(cw, ch, &shadow, enabled)
    }

    /// 对裁剪后的卡片像素应用外阴影并更新输出缓存。
    fn finish_shadow(
        &mut self,
        w: i32,
        h: i32,
        params: &ShadowParams,
        enabled: bool,
    ) -> (i32, i32, Vec<u32>, ShadowInsets) {
        if w <= 0 || h <= 0 || self.out.is_empty() {
            self.out.clear();
            self.out_w = 0;
            self.out_h = 0;
            return (0, 0, Vec::new(), ShadowInsets::ZERO);
        }
        let card = std::mem::take(&mut self.out);
        let (ow, oh, out, insets) = apply_card_shadow(&card, w, h, self.scale, params, enabled);
        self.out = out;
        self.out_w = ow;
        self.out_h = oh;
        (ow, oh, self.out.clone(), insets)
    }

    /// 按估算尺寸画一帧，被裁就放大该维度重画，返回内容区物理尺寸。
    fn paint_until_fits(&mut self, mut lw: f32, mut lh: f32) -> (i32, i32) {
        // 估算准不准只能靠观察重画次数；排查「怎么画了两轮」时打开 XIME_POPUP_TRACE
        let trace = std::env::var_os("XIME_POPUP_TRACE").is_some();
        let mut last = (0, 0);
        for pass in 1..=MAX_GROW_PASSES {
            let (cw, ch) = self.ensure_canvas(lw, lh);
            let Some((x1, y1)) = self.draw_bbox(cw, ch) else {
                // 无内容：清空输出
                self.out.clear();
                self.out_w = 0;
                self.out_h = 0;
                return (0, 0);
            };
            let clip_x = x1 >= cw - 1;
            let clip_y = y1 >= ch - 1;
            if trace {
                eprintln!(
                    "xime: [slint] 第 {pass} 轮 画布 {cw}x{ch} 内容 {}x{} 贴边 x={clip_x} y={clip_y}",
                    x1 + 1,
                    y1 + 1
                );
            }
            if !clip_x && !clip_y {
                return self.crop(x1, y1, cw);
            }
            last = (x1, y1);
            // 只在真的贴边的那一维上翻倍，另一维保持——避免无谓地把画布面积翻番
            let mut grew = false;
            if clip_x && lw < MAX_LOGICAL_W {
                lw = (lw * 2.0).min(MAX_LOGICAL_W);
                grew = true;
            }
            if clip_y && lh < MAX_LOGICAL_H {
                lh = (lh * 2.0).min(MAX_LOGICAL_H);
                grew = true;
            }
            // 已到上限：接受裁剪，不再重画
            if !grew {
                return self.crop(last.0, last.1, cw);
            }
        }
        self.crop(last.0, last.1, self.canvas_w)
    }

    /// 切换提示的尺寸估算：16px 标签 + 10px 左右留白，最小宽 36px、高 32px。
    ///
    /// 估大不估小——最终尺寸由 alpha 包围盒裁出来，多画几个像素没代价，
    /// 估小了就得多画一轮。
    fn estimate_osd(&self, label: &str) -> (f32, f32) {
        let text_w: f32 = label
            .chars()
            .map(|ch| if ch.is_ascii() { 16.0 * 0.56 } else { 16.0 })
            .sum();
        let w = (text_w + 20.0).max(36.0) + 2.0;
        let h = 32.0 + 2.0;
        (w, h)
    }

    /// 按统一候选帧估算需要的逻辑画布尺寸。
    ///
    /// 只求「略微高估」：估小了会多一轮重画，估大了只是多画几条空白像素列。
    fn estimate(&self, frame: &CandidateFrame) -> (f32, f32) {
        let th = self.ui.global::<Theme>();
        let font = th.get_font_size();
        let row_h = th.get_row_height();
        let pad_x = th.get_pad_x();
        let pad_y = th.get_pad_y();
        let item_pad = th.get_item_pad_x();
        let item_gap = th.get_item_gap();
        let row_gap = th.get_row_gap();
        let border_w = th.get_border_w();
        let min_width = th.get_min_width();
        let with_dot = th.get_with_dot();
        let show_bar = th.get_show_selected_bar();
        let emoji_w = font + 4.0;
        let pager_font = (font - 2.0).max(11.0);

        let show_predit = th.get_show_preedit() && !frame.preedit.is_empty();
        let show_pager = th.get_show_page_number() && frame.page_count > 1;
        let header_visible = th.get_show_header() && (show_predit || show_pager);
        // 首行高度 + 外层 VerticalLayout 的 2px 间距
        let header_h = (font + 10.0).max(26.0);
        let header_block = if header_visible { header_h + 2.0 } else { 0.0 };
        let header_w = if header_visible {
            let preedit_w = if show_predit {
                estimate_text_w(&frame.preedit, font, emoji_w) + 1.5 + 1.5
            } else {
                0.0
            };
            let pager_w = if show_pager {
                let page_text = format!("{} / {}", frame.page_index + 1, frame.page_count);
                estimate_text_w(&page_text, pager_font, pager_font + 4.0) + 18.0 * 2.0 + 2.0 * 2.0
            } else {
                0.0
            };
            // 左右 padding(6+4) + 子布局间距预留
            6.0 + 4.0 + preedit_w + pager_w + 18.0
        } else {
            0.0
        };

        let list_pager = !header_visible && frame.page_count > 1;
        let arrows = if list_pager {
            frame.has_prev as usize + frame.has_next as usize
        } else {
            0
        };
        let arrows_f = arrows as f32;

        let num_font = (font * 0.8).max(10.0);
        let num_mul = if with_dot { 2.0 } else { 1.0 };
        let bar_reserve = if show_bar { 6.0 } else { 0.0 };
        let widths: Vec<f32> = frame
            .cands
            .iter()
            .enumerate()
            .map(|(i, text)| {
                let digits = (i + 1).to_string().len() as f32;
                let num_w = digits * num_font * 0.62 * num_mul;
                item_pad * 2.0 + num_w + 4.0 + bar_reserve + estimate_text_w(text, font, emoji_w)
            })
            .collect();

        let n = frame.cands.len() as f32;
        let (list_w, list_h) = match self.layout {
            Layout::Horizontal => {
                let content_w: f32 = widths.iter().sum();
                let arrow_w = arrows_f * (pager_font * 0.6);
                let items = n + arrows_f;
                let w = content_w + arrow_w + (items - 1.0).max(0.0) * item_gap;
                (w, row_h)
            }
            Layout::Vertical => {
                let w = widths.iter().copied().fold(0.0, f32::max);
                let items = n + arrows_f;
                let h = n * row_h + arrows_f * pager_font + (items - 1.0).max(0.0) * row_gap;
                (w, h)
            }
            Layout::Grid => {
                let cols = self.cols.max(1) as usize;
                let cell = grid_cell_w(&frame.cands, item_pad, font, with_dot, show_bar);
                let chunks: Vec<&[String]> = frame.cands.chunks(cols).collect();
                let row_w = chunks
                    .iter()
                    .map(|r| cell * r.len() as f32 + item_gap * r.len().saturating_sub(1) as f32)
                    .fold(0.0, f32::max);
                let rows = chunks.len() as f32;
                let items = rows + arrows_f;
                let h = rows * row_h + arrows_f * pager_font + (items - 1.0).max(0.0) * row_gap;
                (row_w, h)
            }
        };

        let mut w = list_w.max(header_w) + pad_x * 2.0 + border_w * 2.0;
        let mut h = header_block + list_h + pad_y * 2.0 + border_w * 2.0;
        w = w.max(min_width);
        // 留 2px 余量：估得刚好时，贴着边缘的像素容易被误判成「被裁」而多画一轮
        w += 2.0;
        h += 2.0;
        (
            w.clamp(MIN_LOGICAL_W, MAX_LOGICAL_W),
            h.clamp(MIN_LOGICAL_H, MAX_LOGICAL_H),
        )
    }

    /// 按逻辑尺寸分配物理画布（尺寸没变就复用并清零），返回物理宽高。
    fn ensure_canvas(&mut self, logical_w: f32, logical_h: f32) -> (i32, i32) {
        let cw = ((logical_w * self.scale).ceil() as i32).max(1);
        let ch = ((logical_h * self.scale).ceil() as i32).max(1);
        if self.canvas_w != cw || self.canvas_h != ch || self.buf.len() != (cw * ch) as usize {
            self.canvas_w = cw;
            self.canvas_h = ch;
            self.buf = vec![
                PremultipliedRgbaColor {
                    red: 0,
                    green: 0,
                    blue: 0,
                    alpha: 0
                };
                (cw * ch) as usize
            ];
        } else {
            // 复用旧缓冲时必须先清空：上一帧的像素会被 alpha 包围盒算进来
            for p in self.buf.iter_mut() {
                *p = PremultipliedRgbaColor {
                    red: 0,
                    green: 0,
                    blue: 0,
                    alpha: 0,
                };
            }
        }
        (cw, ch)
    }

    /// 在给定物理画布上画一帧，返回内容包围盒的右下角（左上角恒为 0,0）。
    /// None 表示整块画布全透明，即没有可显示的内容。
    fn draw_bbox(&mut self, cw: i32, ch: i32) -> Option<(i32, i32)> {
        // set_size 传物理尺寸，Slint 已知道 scale，会把逻辑布局放大到这块
        // 物理画布上（字体、圆角、间距都按比例）。
        self.window
            .window()
            .set_size(PhysicalSize::new(cw as u32, ch as u32));
        self.window.request_redraw();
        let win = self.window.clone();
        let buf = &mut self.buf[..];
        win.draw_if_needed(|renderer| {
            renderer.render(buf, cw as usize);
        });

        let (mut x1, mut y1) = (-1, -1);
        for y in 0..ch {
            let row = (y * cw) as usize;
            for x in 0..cw {
                if self.buf[row + x as usize].alpha > 0 {
                    if x > x1 {
                        x1 = x;
                    }
                    if y > y1 {
                        y1 = y;
                    }
                }
            }
        }
        if x1 < 0 {
            None
        } else {
            Some((x1, y1))
        }
    }

    /// 把包围盒内的像素裁成 ARGB8888 输出（预乘值原样搬运，不二次预乘）。
    fn crop(&mut self, x1: i32, y1: i32, cw: i32) -> (i32, i32) {
        let (w, h) = (x1 + 1, y1 + 1);
        self.out.clear();
        self.out.reserve((w * h) as usize);
        for y in 0..h {
            let row = (y * cw) as usize;
            for x in 0..w {
                self.out.push(to_argb(self.buf[row + x as usize]));
            }
        }
        self.out_w = w;
        self.out_h = h;
        (w, h)
    }

    /// 把裁剪后的内容写成 24 位 BMP（--ui-probe 肉眼校验用）。
    /// 圆角处为半透明，BMP 无 alpha 通道，这里合成到棋盘格背景。
    pub fn write_bmp(&self, path: &str, check: bool) -> std::io::Result<()> {
        use std::io::Write;
        let (w, h) = (self.out_w, self.out_h);
        if w <= 0 || h <= 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "空内容",
            ));
        }
        let row_size = ((w * 3 + 3) & !3) as usize;
        let img_size = row_size * h as usize;
        let mut hdr = [0u8; 54];
        hdr[0] = b'B';
        hdr[1] = b'M';
        hdr[2..6].copy_from_slice(&((54 + img_size) as u32).to_le_bytes());
        hdr[10..14].copy_from_slice(&54u32.to_le_bytes());
        hdr[14..18].copy_from_slice(&40u32.to_le_bytes());
        hdr[18..22].copy_from_slice(&w.to_le_bytes());
        hdr[22..26].copy_from_slice(&h.to_le_bytes());
        hdr[26..28].copy_from_slice(&1u16.to_le_bytes());
        hdr[28..30].copy_from_slice(&24u16.to_le_bytes());
        hdr[34..38].copy_from_slice(&(img_size as u32).to_le_bytes());
        let mut f = std::fs::File::create(path)?;
        f.write_all(&hdr)?;
        let pad = row_size - (w * 3) as usize;
        for yy in (0..h).rev() {
            for xx in 0..w {
                let p = self.out[(yy * w + xx) as usize];
                let a = (p >> 24) & 0xFF;
                let (r, g, b) = ((p >> 16) & 0xFF, (p >> 8) & 0xFF, p & 0xFF);
                let (br, bg, bb): (u32, u32, u32) = if check && ((xx / 8 + yy / 8) & 1) == 0 {
                    (238, 238, 238)
                } else if check {
                    (204, 204, 204)
                } else {
                    (255, 255, 255)
                };
                let inv = 255 - a;
                let rr = (r + br * inv / 255).min(255);
                let gg = (g + bg * inv / 255).min(255);
                let bb2 = (b + bb * inv / 255).min(255);
                f.write_all(&[bb2 as u8, gg as u8, rr as u8])?;
            }
            for _ in 0..pad {
                f.write_all(&[0])?;
            }
        }
        Ok(())
    }
}

/// 预乘 RGBA8 → ARGB8888。Slint 输出的 RGB 分量已经预乘过 alpha，
/// 这里只是重新排布字节序（wl_shm 的 ARGB8888 在小端下即 BGRA 存储）。
#[inline]
pub fn to_argb(p: PremultipliedRgbaColor) -> u32 {
    ((p.alpha as u32) << 24) | ((p.red as u32) << 16) | ((p.green as u32) << 8) | (p.blue as u32)
}

// ---------------------------------------------------------------- 共享渲染线程

/// 渲染线程能执行的最小后端接口。
///
/// 真实实现是 [`SlintUi`]；单测用 `MockBackend` 验证 RPC、去重与并发语义，
/// 从而**不必在主包测试进程里调用 `SlintUi::new()`**——那会与
/// `settings/view_slint.rs` 的单测争抢进程级唯一的 `slint::platform::set_platform`。
trait RenderBackend {
    fn set_scale(&mut self, scale: f32);
    fn reload(&mut self, style: &Style);
    fn render_frame(&mut self, frame: &CandidateFrame) -> (i32, i32, Vec<u32>, ShadowInsets);
    fn render_osd(&mut self, label: &str) -> (i32, i32, Vec<u32>, ShadowInsets);
}

impl RenderBackend for SlintUi {
    fn set_scale(&mut self, scale: f32) {
        SlintUi::set_scale(self, scale);
    }

    fn reload(&mut self, style: &Style) {
        SlintUi::reload(self, style);
    }

    fn render_frame(&mut self, frame: &CandidateFrame) -> (i32, i32, Vec<u32>, ShadowInsets) {
        SlintUi::render_frame(self, frame)
    }

    fn render_osd(&mut self, label: &str) -> (i32, i32, Vec<u32>, ShadowInsets) {
        SlintUi::render_osd(self, label)
    }
}

/// 渲染请求。`scale` 与 `style` 随请求一起携带，而不是先发 `SetScale` 再发
/// `RenderFrame`：Wayland 1.5x 屏与 XWayland 1x 屏并发请求时，两次调用不会在
/// 通道里交错成「A 设完 scale 被 B 改掉，A 再渲染」。
enum RenderReq {
    RenderFrame {
        frame: CandidateFrame,
        scale: f32,
        style: Style,
        reply: Sender<(i32, i32, Vec<u32>, ShadowInsets)>,
    },
    RenderOsd {
        label: String,
        scale: f32,
        style: Style,
        reply: Sender<(i32, i32, Vec<u32>, ShadowInsets)>,
    },
    /// 配置热重载预热：下一帧若带同样的 style 就不再重复写主题。
    Reload { style: Style },
}

/// 进程级共享的 Slint 渲染句柄。
///
/// 进程内只有一条 `xime-slint-render` 线程持有 `!Send` 的 `SlintUi`；所有前端
/// （Wayland 候选窗、layer_popup、x11_popup）只拿这个 `Clone + Send + Sync`
/// 的句柄发请求。`set_platform` 因此在整个进程里只调用一次。
#[derive(Clone)]
pub struct SharedSlint {
    tx: Sender<RenderReq>,
}

impl SharedSlint {
    /// 首次调用时拉起渲染线程并初始化 `SlintUi`；失败返回 `None`（调用方回退 Canvas）。
    pub fn get(scale: f32, style: &Style) -> Option<SharedSlint> {
        static SHARED: OnceLock<Option<SharedSlint>> = OnceLock::new();
        SHARED.get_or_init(|| Self::init(scale, style)).clone()
    }

    fn init(scale: f32, style: &Style) -> Option<SharedSlint> {
        let (tx, rx) = mpsc::channel();
        let (ready_tx, ready_rx) = mpsc::channel::<bool>();
        let style = style.clone();
        let spawned = thread::Builder::new()
            .name("xime-slint-render".into())
            .spawn(move || match SlintUi::new(scale, &style) {
                Some(ui) => {
                    let _ = ready_tx.send(true);
                    run_worker(ui, scale, style, rx);
                }
                None => {
                    let _ = ready_tx.send(false);
                }
            });
        if spawned.is_err() {
            return None;
        }
        // 初始化失败时线程会直接退出并丢掉 rx；这里等到明确的 true 才算成功。
        match ready_rx.recv_timeout(std::time::Duration::from_secs(5)) {
            Ok(true) => Some(SharedSlint { tx }),
            _ => None,
        }
    }

    /// 渲染统一候选帧，返回物理尺寸、像素与阴影留白（逻辑像素）。
    pub fn render_frame(
        &self,
        frame: &CandidateFrame,
        scale: f32,
        style: &Style,
    ) -> Option<(i32, i32, Vec<u32>, ShadowInsets)> {
        let (reply, rx) = mpsc::channel();
        self.tx
            .send(RenderReq::RenderFrame {
                frame: frame.clone(),
                scale,
                style: style.clone(),
                reply,
            })
            .ok()?;
        rx.recv().ok()
    }

    /// 渲染切换提示（卡片风 OSD），返回物理尺寸、像素与阴影留白（逻辑像素）。
    pub fn render_osd(
        &self,
        label: &str,
        scale: f32,
        style: &Style,
    ) -> Option<(i32, i32, Vec<u32>, ShadowInsets)> {
        let (reply, rx) = mpsc::channel();
        self.tx
            .send(RenderReq::RenderOsd {
                label: label.to_string(),
                scale,
                style: style.clone(),
                reply,
            })
            .ok()?;
        rx.recv().ok()
    }

    /// 配置热重载：异步预热主题。真正的渲染请求仍会自带 style，因此丢一帧
    /// Reload 不会影响正确性。
    pub fn reload(&self, style: &Style) {
        let _ = self.tx.send(RenderReq::Reload {
            style: style.clone(),
        });
    }
}

fn run_worker<B: RenderBackend>(
    mut backend: B,
    init_scale: f32,
    init_style: Style,
    rx: Receiver<RenderReq>,
) {
    let mut cur_scale = init_scale;
    let mut cur_style = init_style;
    while let Ok(req) = rx.recv() {
        match req {
            RenderReq::RenderFrame {
                frame,
                scale,
                style,
                reply,
            } => {
                apply_backend_state(&mut backend, &mut cur_scale, &mut cur_style, scale, &style);
                let _ = reply.send(backend.render_frame(&frame));
            }
            RenderReq::RenderOsd {
                label,
                scale,
                style,
                reply,
            } => {
                apply_backend_state(&mut backend, &mut cur_scale, &mut cur_style, scale, &style);
                let _ = reply.send(backend.render_osd(&label));
            }
            RenderReq::Reload { style } => {
                if style != cur_style {
                    backend.reload(&style);
                    cur_style = style;
                }
            }
        }
    }
}

fn apply_backend_state<B: RenderBackend>(
    backend: &mut B,
    cur_scale: &mut f32,
    cur_style: &mut Style,
    scale: f32,
    style: &Style,
) {
    // 与 SlintUi::set_scale 的夹紧规则保持一致，避免把非法值记进 cur_scale。
    let scale = if scale.is_finite() && scale > 0.0 {
        scale.clamp(0.5, 4.0)
    } else {
        1.0
    };
    if (scale - *cur_scale).abs() >= 0.001 {
        backend.set_scale(scale);
        *cur_scale = scale;
    }
    if style != &*cur_style {
        backend.reload(style);
        *cur_style = style.clone();
    }
}

#[cfg(test)]
mod shared_tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    struct MockBackend {
        log: Arc<Mutex<Vec<String>>>,
        scale: f32,
    }

    impl RenderBackend for MockBackend {
        fn set_scale(&mut self, scale: f32) {
            self.scale = scale;
            self.log.lock().unwrap().push(format!("scale={scale}"));
        }

        fn reload(&mut self, style: &Style) {
            self.log
                .lock()
                .unwrap()
                .push(format!("reload.dark={}", style.dark));
        }

        fn render_frame(&mut self, frame: &CandidateFrame) -> (i32, i32, Vec<u32>, ShadowInsets) {
            let flags = match (frame.has_prev, frame.has_next) {
                (true, true) => "pn",
                (true, false) => "p",
                (false, true) => "n",
                _ => "-",
            };
            self.log.lock().unwrap().push(format!(
                "frame@{sc}:{}:sel{}:p{}/{}:{}:{flags}",
                frame.cands.len(),
                frame.selected,
                frame.page_index,
                frame.page_count,
                frame.preedit,
                sc = self.scale
            ));
            (
                frame.cands.len() as i32 + 1,
                frame.cands.len() as i32 + 2,
                vec![0xAB; frame.cands.len().max(1)],
                ShadowInsets {
                    left: 10,
                    top: 6,
                    right: 10,
                    bottom: 14,
                },
            )
        }

        fn render_osd(&mut self, label: &str) -> (i32, i32, Vec<u32>, ShadowInsets) {
            self.log
                .lock()
                .unwrap()
                .push(format!("osd@{sc}:{label}", sc = self.scale));
            (
                label.chars().count() as i32 + 1,
                3,
                vec![0xCD],
                ShadowInsets {
                    left: 8,
                    top: 6,
                    right: 8,
                    bottom: 10,
                },
            )
        }
    }

    fn style(dark: bool) -> Style {
        Style {
            layout: crate::popup::Layout::Horizontal,
            cols: 9,
            dark,
            theme: crate::config::Theme::default(),
        }
    }

    fn frame(cands: &[&str]) -> CandidateFrame {
        CandidateFrame {
            cands: cands.iter().map(|s| s.to_string()).collect(),
            ..CandidateFrame::default()
        }
    }

    fn mock_handle(init_style: Style) -> (SharedSlint, Arc<Mutex<Vec<String>>>) {
        let (tx, rx) = mpsc::channel();
        let log = Arc::new(Mutex::new(Vec::new()));
        let backend = MockBackend {
            log: log.clone(),
            scale: 1.0,
        };
        thread::spawn(move || run_worker(backend, 1.0, init_style, rx));
        (SharedSlint { tx }, log)
    }

    #[test]
    fn worker_skips_redundant_scale_and_style_updates() {
        let base = style(false);
        let (ui, log) = mock_handle(base.clone());

        ui.render_frame(&frame(&["a"]), 1.0, &base).unwrap();
        let mut second = frame(&["b"]);
        second.has_prev = true;
        ui.render_frame(&second, 1.0, &base).unwrap();

        let before = log.lock().unwrap().clone();
        assert_eq!(
            before,
            vec![
                "frame@1:1:sel0:p0/1::-".to_string(),
                "frame@1:1:sel0:p0/1::p".to_string()
            ],
            "scale/style 未变化时不应触发 set_scale / reload"
        );

        let dark = style(true);
        let mut third = frame(&["c"]);
        third.has_next = true;
        ui.render_frame(&third, 2.0, &dark).unwrap();
        let after = log.lock().unwrap().clone();
        assert_eq!(
            &after[2..],
            &[
                "scale=2".to_string(),
                "reload.dark=true".to_string(),
                "frame@2:1:sel0:p0/1::n".to_string(),
            ]
        );
    }

    #[test]
    fn worker_switches_scale_and_style_between_concurrent_callers() {
        let base = style(false);
        let (ui, log) = mock_handle(base.clone());
        let other = style(true);

        ui.render_frame(&frame(&["a"]), 1.5, &base).unwrap();
        ui.render_frame(&frame(&["b"]), 1.0, &other).unwrap();
        ui.render_frame(&frame(&["c"]), 1.5, &base).unwrap();

        let entries = log.lock().unwrap().clone();
        assert_eq!(
            entries,
            vec![
                "scale=1.5".to_string(),
                "frame@1.5:1:sel0:p0/1::-".to_string(),
                "scale=1".to_string(),
                "reload.dark=true".to_string(),
                "frame@1:1:sel0:p0/1::-".to_string(),
                "scale=1.5".to_string(),
                "reload.dark=false".to_string(),
                "frame@1.5:1:sel0:p0/1::-".to_string(),
            ]
        );
    }

    /// MockBackend 验证 render_frame RPC 透传完整字段与 ShadowInsets。
    #[test]
    fn worker_handles_render_frame_and_osd_requests() {
        let base = style(false);
        let (ui, log) = mock_handle(base.clone());

        let f = CandidateFrame {
            preedit: "ni".into(),
            cands: vec!["nihao".into()],
            selected: 1,
            page_index: 1,
            page_count: 3,
            has_prev: true,
            has_next: false,
            mode: Mode::Zh,
        };
        let (w, h, px, insets) = ui.render_frame(&f, 1.0, &base).unwrap();
        assert_eq!((w, h), (2, 3));
        assert_eq!(px, vec![0xAB]);
        assert_eq!(
            insets,
            ShadowInsets {
                left: 10,
                top: 6,
                right: 10,
                bottom: 14
            }
        );
        assert_eq!(
            log.lock().unwrap().last().unwrap(),
            "frame@1:1:sel1:p1/3:ni:p"
        );

        let (w, h, px, insets) = ui.render_osd("EN", 2.0, &base).unwrap();
        assert_eq!((w, h), (3, 3));
        assert_eq!(px, vec![0xCD]);
        assert_eq!(
            insets,
            ShadowInsets {
                left: 8,
                top: 6,
                right: 8,
                bottom: 10
            }
        );
    }

    /// opacity 只按百分比缩放预乘通道；100 原样返回。
    #[test]
    fn opacity_scales_premultiplied_channels() {
        let c = crate::render::argb(247, 0x28, 0x28, 0x2A);
        assert_eq!(apply_opacity(c, 100), c);
        // 纯白不透明 50% → f=127，各通道与 alpha 同步缩为 127
        assert_eq!(apply_opacity(0xFFFF_FFFF, 50), 0x7F7F_7F7F);
        let half = apply_opacity(0xFFFF_8040, 50);
        let (a, r, g, b) = (
            (half >> 24) & 0xFF,
            (half >> 16) & 0xFF,
            (half >> 8) & 0xFF,
            half & 0xFF,
        );
        assert_eq!(a, 127);
        assert_eq!(r, 127);
        assert!(g < 64 && g > 60);
        assert!(b < 33 && b > 29);
    }

    #[test]
    fn shadow_switch_respects_env_and_theme_flag() {
        assert!(shadow_enabled_with(true, None));
        assert!(shadow_enabled_with(true, Some("1")));
        assert!(!shadow_enabled_with(true, Some("0")));
        assert!(!shadow_enabled_with(true, Some(" false ")));
        assert!(!shadow_enabled_with(false, None));
    }

    /// 圆角外阴影：尺寸扩展、内部像素不变、外侧有透明过渡且不超最大 alpha。
    #[test]
    fn card_shadow_transitions_outside_and_preserves_interior() {
        let (w, h) = (40, 30);
        let pixels = vec![0xFF80_8080u32; (w * h) as usize];
        let (ow, oh, out, insets) = apply_card_shadow(&pixels, w, h, 1.0, &CARD_SHADOW, true);
        assert_eq!((ow, oh), (60, 50));
        assert_eq!(
            insets,
            ShadowInsets {
                left: 10,
                top: 6,
                right: 10,
                bottom: 14
            }
        );

        // 卡片内部像素必须原样保留
        let center = out[((6 + 15) * ow + (10 + 20)) as usize];
        assert_eq!(center, pixels[(15 * w + 20) as usize]);

        // 卡片下缘外侧（offset_y=4 后阴影仍可见）alpha 大于远角
        let below_a = (out[(40 * ow + 30) as usize] >> 24) & 0xFF;
        let far_a = (out[0] >> 24) & 0xFF;
        assert!(below_a > 0, "阴影应当延伸到卡片外侧");
        assert!(below_a > far_a, "越靠近卡片阴影越深: {below_a} vs {far_a}");
        let max_a = (CARD_SHADOW.alpha * 255.0).ceil() as u32;
        assert!(below_a <= max_a, "阴影 alpha 不应超过配置上限");

        // 卡片内但圆角裁剪区外（SDF 在圆角外）不应被内部快速路径跳过
        let corner = out[(6 * ow + 10) as usize];
        assert_eq!(corner >> 24, 0xFF, "不透明源像素合成阴影后仍保持不透明");
    }

    #[test]
    fn card_shadow_disabled_returns_zero_insets_and_same_pixels() {
        let (w, h) = (16, 12);
        let pixels = vec![0xFF11_2233u32; (w * h) as usize];
        let (ow, oh, out, insets) = apply_card_shadow(&pixels, w, h, 1.0, &CARD_SHADOW, false);
        assert_eq!((ow, oh), (w, h));
        assert_eq!(out, pixels);
        assert_eq!(insets, ShadowInsets::ZERO);
        assert!(!shadow_enabled_with(false, Some("1")));
    }

    #[test]
    fn shadow_window_pos_compensates_left_top_insets() {
        let insets = ShadowInsets {
            left: 10,
            top: 6,
            right: 10,
            bottom: 14,
        };
        assert_eq!(shadow_window_pos(100, 200, insets), (90, 194));
        assert_eq!(shadow_window_pos_scaled(100, 200, insets, 2.0), (80, 188));
        assert_eq!(shadow_window_pos(100, 200, ShadowInsets::ZERO), (100, 200));
    }

    #[test]
    fn erfc_approx_matches_reference_points() {
        assert!((erfc_approx(0.0) - 1.0).abs() < 1e-6);
        assert!((erfc_approx(1.0) - 0.1572992).abs() < 1e-5);
        assert!((erfc_approx(-1.0) - (2.0 - 0.1572992)).abs() < 1e-5);
    }
}
