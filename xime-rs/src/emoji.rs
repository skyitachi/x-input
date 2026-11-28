//! 彩色 emoji：词表检索 + ARGB 图集。
//!
//! 正文走 `font.rs` 的 8bpp alpha 图集，emoji 走这里单独的 32bpp 彩色图集：
//! emoji 字形是 CBDT 位图（NotoColorEmoji），颜色信息压不进 alpha 掩码，
//! 只能原样存成 ARGB 再按预乘直接合成。
//!
//! 两份数据都由构建期工具生成，运行时零依赖：
//! - `data/emoji.bin`      `tools/mkemoji.c` 用 FreeType 烘焙
//! - `data/emoji-keys.bin` `scripts/gen-emoji.py` 生成的字母序键索引
//!
//! 词表检索按「前缀」做：拼音键（笑脸 -> xiaolian）与英文名（fire）在同一张表里，
//! 都是小写 ASCII，所以一次二分就能定位，再往后线性收同前缀的条目。

use std::sync::OnceLock;

static ATLAS_RAW: &[u8] = include_bytes!("../data/emoji.bin");
static KEYS_RAW: &[u8] = include_bytes!("../data/emoji-keys.bin");
static VS16_RAW: &[u8] = include_bytes!("../data/emoji-vs16.bin");

const ATLAS_MAGIC: &[u8; 8] = b"XIMEEJ01";
const KEYS_MAGIC: &[u8; 8] = b"XIMEEK01";
const VS16_MAGIC: &[u8; 8] = b"XIMEWV01";
const ATLAS_HDR: usize = 32;
const GLYPH_SIZE: usize = 8;
const KEY_SIZE: usize = 8;

/// 变体选择符：告诉客户端「这个码点按彩色 emoji 表现」。
pub const VS16: char = '\u{FE0F}';
/// 文字表现选择符，作用相反，渲染时同样要跳过（没有字形）
pub const VS15: char = '\u{FE0E}';

fn rd32(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}

fn rd16(b: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([b[off], b[off + 1]])
}

/// 预乘空间逐通道线性插值是安全的：同色系叠加本质就是通道的线性组合。
fn mix(a: u32, b: u32, t: f32) -> u32 {
    let t = t.clamp(0.0, 1.0);
    let ch = |sh: u32| {
        let av = ((a >> sh) & 0xFF) as f32;
        let bv = ((b >> sh) & 0xFF) as f32;
        (((av + (bv - av) * t).round() as u32).min(255)) << sh
    };
    ch(24) | ch(16) | ch(8) | ch(0)
}

/// 该码点的 fully-qualified 形态是否需要再跟一个 U+FE0F。
///
/// `© ® ™ ❤` 这类默认走文字表现的符号，只有补上 VS16 客户端才会用彩色 emoji
/// 字体渲染；词表与键索引都以单码点为索引单位（u32），塞不下第二个码点，
/// 所以生成期单独记一份码点表，检索命中时在这里补回去。
pub fn needs_vs16(cp: u32) -> bool {
    static N: OnceLock<usize> = OnceLock::new();
    let n = *N.get_or_init(|| {
        assert!(VS16_RAW.len() >= 12, "VS16 码点表被截断");
        assert_eq!(&VS16_RAW[0..8], VS16_MAGIC, "VS16 码点表标记不匹配");
        rd32(VS16_RAW, 8) as usize
    });
    // 生成器按码点升序写入，二分即可；用 rd32 避免依赖切片对齐
    let (mut lo, mut hi) = (0usize, n);
    while lo < hi {
        let mid = (lo + hi) / 2;
        let v = rd32(VS16_RAW, 12 + mid * 4);
        if v == cp {
            return true;
        }
        if v < cp {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    false
}

// ---------------------------------------------------------------------------
// 图集
// ---------------------------------------------------------------------------

pub struct Glyphs {
    /// 格子边长（正方形，24 表示 24×24）
    pub cell: i32,
    cols: i32,
    glyphs: &'static [u8],
    pixels: &'static [u8],
    /// 一行像素的字节数。图集是一整张大图，跨过一格要继续走完整行宽
    stride: usize,
}

impl Glyphs {
    fn parse() -> Glyphs {
        assert!(ATLAS_RAW.len() > ATLAS_HDR, "emoji 图集被截断");
        assert_eq!(&ATLAS_RAW[0..8], ATLAS_MAGIC, "emoji 图集标记不匹配，请重新跑 make emoji");

        let cell = rd32(ATLAS_RAW, 8) as i32;
        let cols = rd32(ATLAS_RAW, 16) as i32;
        let n = rd32(ATLAS_RAW, 28) as usize;
        let goff = ATLAS_HDR;
        let poff = goff + n * GLYPH_SIZE;

        Glyphs {
            cell,
            cols: cols.max(1),
            glyphs: &ATLAS_RAW[goff..poff],
            pixels: &ATLAS_RAW[poff..],
            stride: cols as usize * cell as usize * 4,
        }
    }

    pub fn get() -> &'static Glyphs {
        static G: OnceLock<Glyphs> = OnceLock::new();
        G.get_or_init(Glyphs::parse)
    }

    fn count(&self) -> usize {
        self.glyphs.len() / GLYPH_SIZE
    }

    /// 二分查码点。索引按码点升序生成（与 font.rs 同一套约定）。
    pub fn lookup(&self, cp: u32) -> Option<(u16, u16)> {
        let (mut lo, mut hi) = (0i32, self.count() as i32 - 1);
        while lo <= hi {
            let mid = (lo + hi) / 2;
            let base = mid as usize * GLYPH_SIZE;
            let gcp = rd32(self.glyphs, base);
            if gcp == cp {
                return Some((rd16(self.glyphs, base + 4), rd16(self.glyphs, base + 6)));
            }
            if gcp < cp {
                lo = mid + 1;
            } else {
                hi = mid - 1;
            }
        }
        None
    }

    /// 取格子内 (x, y) 处的像素，已是预乘 ARGB8888，可直接交给 `blend_into`
    pub fn pixel(&self, cell: u16, x: i32, y: i32) -> u32 {
        if x < 0 || y < 0 || x >= self.cell || y >= self.cell {
            return 0;
        }
        let cx = (cell as i32 % self.cols) * self.cell;
        let cy = (cell as i32 / self.cols) * self.cell;
        let off = (cy + y) as usize * self.stride + (cx + x) as usize * 4;
        u32::from_le_bytes([
            self.pixels[off],
            self.pixels[off + 1],
            self.pixels[off + 2],
            self.pixels[off + 3],
        ])
    }

    /// 双线性采样，坐标是格内浮点像素。
    ///
    /// Canvas 那条路 1:1 直接叠像素，用不上；Slint 那条要按 scale 缩放到物理
    /// 像素，交给 Slint 自己缩放会退化成最近邻（HiDPI 下是明显的格子），
    /// 所以先在这里重采样好，让 Slint 按 1:1 贴图。
    pub fn bilerp(&self, cell: u16, fx: f32, fy: f32) -> u32 {
        let x0 = fx.floor() as i32;
        let y0 = fy.floor() as i32;
        let tx = fx - x0 as f32;
        let ty = fy - y0 as f32;
        let top = mix(
            self.pixel(cell, x0, y0),
            self.pixel(cell, x0 + 1, y0),
            tx,
        );
        let bot = mix(
            self.pixel(cell, x0, y0 + 1),
            self.pixel(cell, x0 + 1, y0 + 1),
            tx,
        );
        mix(top, bot, ty)
    }
}

// ---------------------------------------------------------------------------
// 键索引
// ---------------------------------------------------------------------------

pub struct Keys {
    n: usize,
    tbl: &'static [u8],
    blob: &'static [u8],
}

impl Keys {
    fn parse() -> Keys {
        assert!(KEYS_RAW.len() > ATLAS_HDR, "emoji 键索引被截断");
        assert_eq!(&KEYS_RAW[0..8], KEYS_MAGIC, "emoji 键索引标记不匹配");

        let n = rd32(KEYS_RAW, 8) as usize;
        let blen = rd32(KEYS_RAW, 12) as usize;
        let toff = 32;
        let boff = toff + n * KEY_SIZE;

        Keys {
            n,
            tbl: &KEYS_RAW[toff..toff + n * KEY_SIZE],
            blob: &KEYS_RAW[boff..boff + blen],
        }
    }

    pub fn get() -> &'static Keys {
        static K: OnceLock<Keys> = OnceLock::new();
        K.get_or_init(Keys::parse)
    }

    fn off_at(&self, i: usize) -> usize {
        rd32(self.tbl, i * KEY_SIZE) as usize
    }

    fn cp_at(&self, i: usize) -> u32 {
        rd32(self.tbl, i * KEY_SIZE + 4)
    }

    /// 第 i 条的键。blob 里是 NUL 结尾的 ASCII，直接当 &str 用。
    fn key_at(&self, i: usize) -> &'static str {
        let o = self.off_at(i);
        let end = self.blob[o..].iter().position(|&b| b == 0).map_or(self.blob.len(), |p| o + p);
        // blob 是 ASCII 且内容来自我们自己的生成器，越界即数据损坏
        std::str::from_utf8(&self.blob[o..end]).unwrap_or("")
    }

    /// 前缀检索：返回命中的 emoji 字符串，按词表顺序、去重、最多 max 个。
    ///
    /// 键表按字母序排，所以先二分到第一个 >= prefix 的位置，再往后收同前缀项。
    /// 一个 emoji 常有多条键（face / grinning / grinningface），命中多次只留第一次。
    ///
    /// 返回的是 `String` 而不是 `char`：需要 VS16 的码点（约 207 个）必须补上
    /// U+FE0F 再交给客户端，否则候选窗里是彩色、上屏变成黑白文字符号。
    pub fn search(&self, prefix: &str, max: usize) -> Vec<String> {
        if prefix.is_empty() || max == 0 {
            return Vec::new();
        }
        let (mut lo, mut hi) = (0usize, self.n);
        while lo < hi {
            let mid = (lo + hi) / 2;
            if self.key_at(mid) < prefix {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }

        let mut out: Vec<String> = Vec::with_capacity(max);
        let mut i = lo;
        while i < self.n && out.len() < max {
            let k = self.key_at(i);
            if !k.starts_with(prefix) {
                break;
            }
            if let Some(ch) = char::from_u32(self.cp_at(i)) {
                let mut s = String::with_capacity(8);
                s.push(ch);
                if needs_vs16(ch as u32) {
                    s.push(VS16);
                }
                if !out.contains(&s) {
                    out.push(s);
                }
            }
            i += 1;
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn atlas_parses_and_has_colour() {
        let g = Glyphs::get();
        assert_eq!(g.cell, 24);
        let c = g.lookup(0x1F600).expect("图集里应有 😀");
        // 中间偏上的像素通常落在脸上，应当有颜色而不是全透明
        let mut opaque = 0;
        for y in 0..g.cell {
            for x in 0..g.cell {
                if g.pixel(c.0, x, y) >> 24 != 0 {
                    opaque += 1;
                }
            }
        }
        assert!(opaque > 100, "😀 的不透明像素太少: {opaque}");
    }

    #[test]
    fn pinyin_key_finds_emoji() {
        let v = Keys::get().search("xiaolian", 4);
        assert!(!v.is_empty(), "xiaolian 应能命中笑脸类 emoji");
    }

    #[test]
    fn english_key_finds_emoji() {
        let v = Keys::get().search("fire", 8);
        assert!(v.iter().any(|s| s == "🔥"), "fire 应命中 🔥: {v:?}");
    }

    #[test]
    fn prefix_match_is_bounded_and_deduped() {
        let v = Keys::get().search("grin", 6);
        assert!(v.len() <= 6);
        let mut d = v.clone();
        d.dedup();
        assert_eq!(v.len(), d.len(), "候选出现重复: {v:?}");
    }

    #[test]
    fn empty_or_unknown_input_yields_nothing() {
        assert!(Keys::get().search("", 4).is_empty());
        assert!(Keys::get().search("zzzzqqq", 4).is_empty());
    }

    #[test]
    fn text_presentation_emoji_gets_vs16() {
        // ❤ 默认是文字表现，必须补 VS16 客户端才按彩色 emoji 上屏
        assert!(needs_vs16('❤' as u32));
        assert!(needs_vs16('©' as u32));
        // 😀 本身就是 emoji 默认表现，补 VS16 反而多余
        assert!(!needs_vs16('😀' as u32));

        // 用只属于它的键，避免被排在更前面的 😍 😻 挤掉（一次最多取 max 个）
        let v = Keys::get().search("redheart", 4);
        assert!(
            v.iter().any(|s| s == "❤\u{FE0F}"),
            "redheart 应命中带 VS16 的 ❤️: {v:?}"
        );
        assert!(!v.iter().any(|s| s == "❤"), "不该再返回裸 ❤: {v:?}");

        let c = Keys::get().search("copyright", 4);
        assert!(
            c.iter().any(|s| s == "©\u{FE0F}"),
            "copyright 应命中带 VS16 的 ©️: {c:?}"
        );
    }

    #[test]
    fn bilerp_keeps_colour_and_alpha() {
        let g = Glyphs::get();
        let (cell, _) = g.lookup(0x1F600).expect("图集里应有 😀");
        // 格子中心附近采样，应当仍是不透明且偏暖的像素
        let p = g.bilerp(cell, 12.0, 10.0);
        assert!(p >> 24 > 200, "中心像素应当不透明: {p:08x}");
        let a = (p >> 24) & 0xFF;
        let r = ((p >> 16) & 0xFF) * 255 / a;
        assert!(r > 180, "中心像素应当偏暖: {p:08x}");
        // 越界坐标不应 panic
        assert_eq!(g.bilerp(cell, -3.0, -3.0), 0);
    }
}
