//! 矢量彩色 emoji：构建期抽轮廓，运行期按目标像素重光栅化。
//!
//! NotoColorEmoji 是 CBDT 内嵌位图字体，只有固定几档像素，放大到 2x/3x 屏只能插值，
//! 边缘必糊。COLRv0 矢量字体（Twemoji）则把每个 emoji 表达成「一组实心填充轮廓 +
//! 调色板颜色」，与分辨率无关：`tools/mkemoji-vec.c` 在构建期把轮廓抽成路径表
//! （`data/emoji-vec.bin`），这里按「逻辑尺寸 × scale」精确光栅化，任意 DPI 都锐利。
//!
//! 数据布局见 `tools/mkemoji-vec.c` 顶部注释；坐标是字体单位，按 upem 归一化，
//! y 轴向上，光栅化时翻转。
//!
//! 命不中的码点（Unicode 15/16 新加的 20 个）仍回退到 `emoji.rs` 的 CBDT 图集，
//! 所以这里只负责「更清晰」，不负责「有没有」。

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

const MAGIC: &[u8; 8] = b"XIMEEV01";
const HDR: usize = 24;
const EMOJI_REC: usize = 18;
const LAYER_REC: usize = 12;

/// 字形在正方形盒子里的占比。
///
/// 与改造前的位图观感对齐：CBDT 图集把 20px 字形放在 24px 格里（0.83），
/// 直接撑满整格会比文字明显大一圈，行内比例失衡。
const GLYPH_FILL: f32 = 0.84;

/// 光栅化结果：预乘 ARGB8888，边长相同（emoji 一律画在正方形盒子里）。
pub struct Raster {
    pub w: i32,
    pub argb: Vec<u32>,
}

struct Rec {
    first: u16,
    n: u16,
    x0: i16,
    y0: i16,
    x1: i16,
    y1: i16,
}

struct Table {
    raw: &'static [u8],
    layers_at: usize,
    cmds_at: usize,
    index: HashMap<u32, Rec>,
}

fn rd16(b: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([b[off], b[off + 1]])
}

fn rd32(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}

fn rdi16(b: &[u8], off: usize) -> i16 {
    i16::from_le_bytes([b[off], b[off + 1]])
}

fn table() -> &'static Table {
    static T: OnceLock<Table> = OnceLock::new();
    T.get_or_init(|| {
        let raw = crate::data::emoji_vec();
        assert!(raw.len() > HDR, "矢量 emoji 数据被截断");
        assert_eq!(&raw[0..8], MAGIC, "矢量 emoji 数据标记不匹配");
        assert!(rd16(raw, 8) > 0, "矢量 emoji 表缺 unitsPerEM");
        let n = rd32(raw, 12) as usize;
        let n_layer = rd32(raw, 16) as usize;
        let layers_at = HDR + n * EMOJI_REC;
        let cmds_at = layers_at + n_layer * LAYER_REC;
        assert!(cmds_at <= raw.len(), "矢量 emoji 数据布局不一致");

        let mut index = HashMap::with_capacity(n);
        for i in 0..n {
            let o = HDR + i * EMOJI_REC;
            let cp = rd32(raw, o);
            if cp == 0 {
                continue; // 该字体没有这个码点
            }
            index.insert(
                cp,
                Rec {
                    first: rd16(raw, o + 4),
                    n: rd16(raw, o + 6),
                    x0: rdi16(raw, o + 8),
                    y0: rdi16(raw, o + 10),
                    x1: rdi16(raw, o + 12),
                    y1: rdi16(raw, o + 14),
                },
            );
        }
        Table {
            raw,
            layers_at,
            cmds_at,
            index,
        }
    })
}

/// 这个码点有没有矢量轮廓。没有时调用方回退到 CBDT 图集。
pub fn has(cp: u32) -> bool {
    enabled() && table().index.contains_key(&cp)
}

/// 允许用环境变量关掉矢量路径，方便和位图图集对照。
fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        !matches!(
            std::env::var("XIME_EMOJI_VEC").as_deref(),
            Ok("0") | Ok("off")
        )
    })
}

type RasterCache = Mutex<HashMap<(u32, i32), Arc<Raster>>>;

fn cache() -> &'static RasterCache {
    static C: OnceLock<RasterCache> = OnceLock::new();
    C.get_or_init(|| Mutex::new(HashMap::new()))
}

/// 把码点 `cp` 光栅化成 `box` × `box` 的预乘 ARGB。
///
/// `box` 是**物理像素**边长。候选窗一次重绘最多也就十几张图，命中缓存后是纯查表，
/// 所以这里不追求增量更新。
pub fn render(cp: u32, box_px: i32) -> Option<Arc<Raster>> {
    if !enabled() {
        return None;
    }
    let n = box_px.clamp(6, 256);
    if let Some(r) = cache().lock().ok()?.get(&(cp, n)) {
        return Some(r.clone());
    }
    let t = table();
    let rec = t.index.get(&cp)?;
    let r = Arc::new(rasterize(t, rec, n));
    if let Ok(mut c) = cache().lock() {
        // 屏幕缩放变化会带来新的尺寸键，限制条数防止无限增长
        if c.len() > 256 {
            c.clear();
        }
        c.insert((cp, n), r.clone());
    }
    Some(r)
}

fn rasterize(t: &Table, rec: &Rec, n: i32) -> Raster {
    let mut pm = tiny_skia::Pixmap::new(n as u32, n as u32).expect("pixmap");
    let gw = (rec.x1 - rec.x0).max(1) as f32;
    let gh = (rec.y1 - rec.y0).max(1) as f32;
    let s = n as f32 * GLYPH_FILL / gw.max(gh);
    // 等比缩放后居中；字体 y 轴向上，转成屏幕坐标要翻转
    let ox = (n as f32 - gw * s) * 0.5 - rec.x0 as f32 * s;
    let oy = (n as f32 - gh * s) * 0.5 + rec.y1 as f32 * s;

    for k in 0..rec.n as usize {
        let lo = t.layers_at + (rec.first as usize + k) * LAYER_REC;
        let argb = rd32(t.raw, lo);
        let off = rd32(t.raw, lo + 4) as usize;
        let len = rd32(t.raw, lo + 8) as usize;
        let seg = &t.raw[t.cmds_at + off..t.cmds_at + off + len];

        let mut pb = tiny_skia::PathBuilder::new();
        let mut i = 0usize;
        let mut started = false;
        while i < seg.len() {
            let op = seg[i];
            i += 1;
            match op {
                0 => {
                    if started {
                        pb.close();
                    }
                }
                1 => {
                    let px = rdi16(seg, i) as f32 * s + ox;
                    let py = oy - rdi16(seg, i + 2) as f32 * s;
                    pb.move_to(px, py);
                    started = true;
                    i += 4;
                }
                2 => {
                    let px = rdi16(seg, i) as f32 * s + ox;
                    let py = oy - rdi16(seg, i + 2) as f32 * s;
                    pb.line_to(px, py);
                    i += 4;
                }
                3 => {
                    let cx = rdi16(seg, i) as f32 * s + ox;
                    let cy = oy - rdi16(seg, i + 2) as f32 * s;
                    let px = rdi16(seg, i + 4) as f32 * s + ox;
                    let py = oy - rdi16(seg, i + 6) as f32 * s;
                    pb.quad_to(cx, cy, px, py);
                    i += 8;
                }
                4 => {
                    let c1x = rdi16(seg, i) as f32 * s + ox;
                    let c1y = oy - rdi16(seg, i + 2) as f32 * s;
                    let c2x = rdi16(seg, i + 4) as f32 * s + ox;
                    let c2y = oy - rdi16(seg, i + 6) as f32 * s;
                    let px = rdi16(seg, i + 8) as f32 * s + ox;
                    let py = oy - rdi16(seg, i + 10) as f32 * s;
                    pb.cubic_to(c1x, c1y, c2x, c2y, px, py);
                    i += 12;
                }
                _ => break,
            }
        }
        let Some(path) = pb.finish() else { continue };
        let mut paint = tiny_skia::Paint::default();
        paint.set_color_rgba8(
            ((argb >> 16) & 0xFF) as u8,
            ((argb >> 8) & 0xFF) as u8,
            (argb & 0xFF) as u8,
            (argb >> 24) as u8,
        );
        paint.anti_alias = true;
        pm.fill_path(
            &path,
            &paint,
            tiny_skia::FillRule::Winding,
            tiny_skia::Transform::identity(),
            None,
        );
    }

    let data = pm.data();
    let mut argb = Vec::with_capacity((n * n) as usize);
    for p in data.as_chunks::<4>().0 {
        // tiny-skia 给的是预乘 RGBA，本项目的 Canvas 用预乘 ARGB
        argb.push(
            ((p[3] as u32) << 24) | ((p[0] as u32) << 16) | ((p[1] as u32) << 8) | p[2] as u32,
        );
    }
    Raster { w: n, argb }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_has_common_emoji() {
        assert!(has('😀' as u32), "笑脸应有矢量轮廓");
        assert!(has('❤' as u32), "红心应有矢量轮廓");
        assert!(!has(0x10FF));
    }

    #[test]
    fn raster_has_pixels_and_is_centered() {
        let r = render('😀' as u32, 24).expect("应有光栅结果");
        assert_eq!(r.w, 24);
        assert_eq!(r.argb.len(), 24 * 24);
        // 中心必被脸填充，四角应基本透明
        let center = r.argb[12 * 24 + 12];
        assert!(center >> 24 > 200, "中心应不透明，实际 {:08x}", center);
        let corner = r.argb[0];
        assert!(corner >> 24 < 16, "左上角应透明，实际 {:08x}", corner);
    }

    #[test]
    fn larger_box_keeps_colour() {
        // 纯矢量：36px 与 24px 走的是同一条路径，只是采样密度不同
        let a = render('🎉' as u32, 24).expect("24");
        let b = render('🎉' as u32, 48).expect("48");
        let opaque = |r: &Raster| {
            r.argb.iter().filter(|p| *p >> 24 > 200).count() as f32 / (r.w * r.w) as f32
        };
        assert!(
            (opaque(&a) - opaque(&b)).abs() < 0.05,
            "两档尺寸的覆盖率应接近"
        );
    }

    #[test]
    fn unknown_codepoint_falls_back() {
        assert!(render(0x1FAE8, 24).is_none(), "新码点应交给位图图集兜底");
    }
}
