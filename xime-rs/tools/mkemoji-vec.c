/*
 * mkemoji-vec —— 从 COLRv0 矢量彩色字体里抽取 emoji 的轮廓图层。
 *
 * 为什么需要它：NotoColorEmoji 是 CBDT 内嵌位图字体，字形只有固定几档像素，
 * 放到 2x/3x 屏上只能插值放大。Twemoji 这类 COLRv0 字体则相反：每个 emoji 是
 * 一组「实心填充的轮廓图层 + 调色板颜色」，与 DPI 无关。构建期把图层轮廓抽成
 * 路径表，运行期就能按任意像素尺寸重新光栅化——真正意义上的矢量。
 *
 * 输出（小端）：
 *   magic(8) "XIMEEV01"
 *   u16 upem, u16 0
 *   u32 n_emoji, u32 n_layers, u32 n_cmds（命令流字节数）
 *   n_emoji × { u32 cp, u16 first_layer, u16 n_layers, i16 xmin, i16 ymin,
 *               i16 xmax, i16 ymax, u16 0 }
 *   n_layers × { u32 argb（直通 alpha）, u32 cmd_off, u32 cmd_len }
 *   n_cmds 字节命令流：op(1B) + 坐标
 *       0 close / 1 move(x,y) / 2 line(x,y) / 3 quad(cx,cy,x,y) / 4 cubic(六坐标)
 *
 * 坐标一律是字体单位（FT_LOAD_NO_SCALE），由运行期按 upem 归一化。
 */
#include <ft2build.h>
#include FT_FREETYPE_H
#include FT_OUTLINE_H
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <stdint.h>

static void die(const char *msg) { fprintf(stderr, "mkemoji-vec: %s\n", msg); exit(1); }

static uint8_t *g_cmds;
static size_t g_cap, g_len;

static void put8(uint8_t v) {
    if (g_len + 1 > g_cap) { g_cap = g_cap ? g_cap * 2 : 1 << 16; g_cmds = realloc(g_cmds, g_cap); }
    g_cmds[g_len++] = v;
}
static void put16(int v) {
    if (g_len + 2 > g_cap) { g_cap = g_cap ? g_cap * 2 : 1 << 16; g_cmds = realloc(g_cmds, g_cap); }
    g_cmds[g_len++] = (uint8_t)(v & 0xFF);
    g_cmds[g_len++] = (uint8_t)((v >> 8) & 0xFF);
}

static int on_move(const FT_Vector *to, void *u) { (void)u; put8(1); put16(to->x); put16(to->y); return 0; }
static int on_line(const FT_Vector *to, void *u) { (void)u; put8(2); put16(to->x); put16(to->y); return 0; }
static int on_conic(const FT_Vector *c, const FT_Vector *to, void *u) {
    (void)u; put8(3); put16(c->x); put16(c->y); put16(to->x); put16(to->y); return 0;
}
static int on_cubic(const FT_Vector *c1, const FT_Vector *c2, const FT_Vector *to, void *u) {
    (void)u; put8(4);
    put16(c1->x); put16(c1->y); put16(c2->x); put16(c2->y); put16(to->x); put16(to->y);
    return 0;
}

static uint32_t be32(const uint8_t *p) { return ((uint32_t)p[0] << 24) | (p[1] << 16) | (p[2] << 8) | p[3]; }
static uint16_t be16(const uint8_t *p) { return (uint16_t)((p[0] << 8) | p[1]); }

typedef struct { uint32_t cp; uint16_t first, n; int16_t xmin, ymin, xmax, ymax; } EmojiRec;
typedef struct { uint32_t argb, off, len; } LayerRec;

typedef struct { uint8_t *data; size_t len; } Blob;

/* 在 SFNT 里按 tag 找表；返回偏移与长度 */
static Blob find_table(Blob f, const char *tag) {
    Blob out = {0, 0};
    uint16_t n = be16(f.data + 4);
    for (uint16_t i = 0; i < n; i++) {
        const uint8_t *r = f.data + 12 + 16 * i;
        if (memcmp(r, tag, 4) == 0) {
            out.data = f.data + be32(r + 8);
            out.len = be32(r + 12);
            return out;
        }
    }
    return out;
}

int main(int argc, char **argv) {
    if (argc < 4) {
        fprintf(stderr, "用法: %s <emoji.txt> <COLRv0.ttf> <out.bin> [全量]\n", argv[0]);
        return 2;
    }
    const char *txt = argv[1], *font = argv[2], *outp = argv[3];

    /* 1. 码点表：每行首列是 emoji，只收单码点的（合成序列画不了） */
    uint32_t *cps = NULL; size_t ncp = 0, cap = 0;
    FILE *tf = fopen(txt, "r");
    if (!tf) die("打不开 emoji.txt");
    char line[512];
    while (fgets(line, sizeof line, tf)) {
        char *tab = strchr(line, '\t');
        if (tab) *tab = 0;
        /* 取首个码点：`©️` 这类是「码点 + VS16」两码点，字形仍按基码点取 */
        const unsigned char *p = (const unsigned char *)line;
        if (*p < 0x80) continue; /* emoji 不会是 ASCII */
        uint32_t c;
        int extra;
        if ((*p & 0xE0) == 0xC0) { c = p[0] & 0x1F; extra = 1; }
        else if ((*p & 0xF0) == 0xE0) { c = p[0] & 0x0F; extra = 2; }
        else if ((*p & 0xF8) == 0xF0) { c = p[0] & 0x07; extra = 3; }
        else continue;
        for (int k = 1; k <= extra; k++) {
            if ((p[k] & 0xC0) != 0x80) { c = 0; break; }
            c = (c << 6) | (p[k] & 0x3F);
        }
        if (!c) continue;
        if (ncp == cap) { cap = cap ? cap * 2 : 1024; cps = realloc(cps, cap * sizeof *cps); }
        cps[ncp++] = c;
    }
    fclose(tf);
    if (!ncp) die("码点表为空");

    /* 2. 字体与两张彩色表 */
    FILE *ff = fopen(font, "rb");
    if (!ff) die("打不开字体");
    fseek(ff, 0, SEEK_END); long sz = ftell(ff); fseek(ff, 0, SEEK_SET);
    Blob fb; fb.len = (size_t)sz; fb.data = malloc(fb.len);
    if (!fb.data || fread(fb.data, 1, fb.len, ff) != fb.len) die("读取字体失败");
    fclose(ff);

    Blob colr = find_table(fb, "COLR"), cpal = find_table(fb, "CPAL");
    if (!colr.data || !cpal.data) die("字体没有 COLR/CPAL 表，不是 COLRv0 矢量彩色字体");

    uint16_t colr_ver = be16(colr.data);
    if (colr_ver != 0) {
        fprintf(stderr, "mkemoji-vec: COLR 版本 %u，本工具只处理 v0（实心图层）\n", colr_ver);
        return 3;
    }
    uint16_t n_base = be16(colr.data + 2);
    uint32_t base_off = be32(colr.data + 4);
    uint32_t layer_off = be32(colr.data + 8);
    const uint8_t *bases = colr.data + base_off;
    const uint8_t *layers = colr.data + layer_off;

    /* CPAL：只取调色板 0；颜色记录是 BGRA 四字节 */
    uint32_t cpal_col_off = be32(cpal.data + 8);
    const uint8_t *colors = cpal.data + cpal_col_off;
    uint16_t n_colors = be16(cpal.data + 6);
    (void)n_colors;

    /* 3. FreeType 只为拿轮廓（NO_SCALE，坐标即字体单位） */
    FT_Library lib;
    if (FT_Init_FreeType(&lib)) die("FreeType 初始化失败");
    FT_Face face;
    if (FT_New_Face(lib, font, 0, &face)) die("打开字体失败");
    if (!face->units_per_EM) die("字体没有 unitsPerEM");

    EmojiRec *er = calloc(ncp, sizeof *er);
    size_t nlay = 0, lay_cap = 0;
    LayerRec *lr = NULL;
    size_t total_cmds = 0;
    int missing = 0;

    for (size_t i = 0; i < ncp; i++) {
        uint32_t cp = cps[i];
        FT_UInt gid = FT_Get_Char_Index(face, cp);
        if (!gid) { missing++; er[i].cp = 0; continue; }

        /* COLR 的 baseGlyphRecords 按 gID 升序，二分定位 */
        int lo = 0, hi = (int)n_base - 1, hit = -1;
        while (lo <= hi) {
            int mid = (lo + hi) / 2;
            uint16_t g = be16(bases + mid * 6);
            if (g == gid) { hit = mid; break; }
            if (g < gid) lo = mid + 1; else hi = mid - 1;
        }
        if (hit < 0) { missing++; er[i].cp = 0; continue; }

        uint16_t first = be16(bases + hit * 6 + 2);
        uint16_t cnt = be16(bases + hit * 6 + 4);
        if (!cnt) { missing++; er[i].cp = 0; continue; }

        er[i].cp = cp;
        er[i].first = (uint16_t)nlay;
        er[i].n = cnt;
        int16_t xmin = 32767, ymin = 32767, xmax = -32768, ymax = -32768;

        for (uint16_t k = 0; k < cnt; k++) {
            const uint8_t *lrec = layers + (size_t)(first + k) * 4;
            uint16_t lgid = be16(lrec);
            uint16_t pidx = be16(lrec + 2);

            uint32_t argb;
            if (pidx == 0xFFFF) {
                argb = 0xFF000000; /* 前景色图层，矢量 emoji 里通常不出现 */
            } else {
                const uint8_t *c = colors + (size_t)pidx * 4;
                argb = ((uint32_t)c[3] << 24) | ((uint32_t)c[2] << 16) | ((uint32_t)c[1] << 8) | c[0];
            }

            if (FT_Load_Glyph(face, lgid, FT_LOAD_NO_SCALE | FT_LOAD_NO_HINTING | FT_LOAD_NO_BITMAP))
                continue;

            size_t start = g_len;
            if (face->glyph->format == FT_GLYPH_FORMAT_OUTLINE) {
                FT_Outline_Funcs fn = { on_move, on_line, on_conic, on_cubic, 0, 0 };
                FT_Outline_Decompose(&face->glyph->outline, &fn, NULL);
                put8(0); /* 闭合 */
            }
            if (g_len == start) continue; /* 空轮廓图层，跳过 */

            FT_BBox bb;
            FT_Outline_Get_CBox(&face->glyph->outline, &bb);
            if (bb.xMin < xmin) xmin = (int16_t)bb.xMin;
            if (bb.yMin < ymin) ymin = (int16_t)bb.yMin;
            if (bb.xMax > xmax) xmax = (int16_t)bb.xMax;
            if (bb.yMax > ymax) ymax = (int16_t)bb.yMax;

            if (nlay == lay_cap) { lay_cap = lay_cap ? lay_cap * 2 : 4096; lr = realloc(lr, lay_cap * sizeof *lr); }
            lr[nlay].argb = argb;
            lr[nlay].off = (uint32_t)start;
            lr[nlay].len = (uint32_t)(g_len - start);
            nlay++;
        }
        if (nlay == er[i].first) { er[i].cp = 0; missing++; continue; }
        er[i].xmin = xmin; er[i].ymin = ymin; er[i].xmax = xmax; er[i].ymax = ymax;
    }
    total_cmds = g_len;

    /* 4. 落盘 */
    FILE *of = fopen(outp, "wb");
    if (!of) die("写不了输出文件");
    fwrite("XIMEEV01", 1, 8, of);
    uint16_t upem = (uint16_t)face->units_per_EM, zero = 0;
    fwrite(&upem, 2, 1, of);
    fwrite(&zero, 2, 1, of);
    uint32_t n_ok = (uint32_t)ncp, n_l = (uint32_t)nlay, n_c = (uint32_t)total_cmds;
    fwrite(&n_ok, 4, 1, of);
    fwrite(&n_l, 4, 1, of);
    fwrite(&n_c, 4, 1, of);
    for (size_t i = 0; i < ncp; i++) {
        fwrite(&er[i].cp, 4, 1, of);
        fwrite(&er[i].first, 2, 1, of);
        fwrite(&er[i].n, 2, 1, of);
        fwrite(&er[i].xmin, 2, 1, of);
        fwrite(&er[i].ymin, 2, 1, of);
        fwrite(&er[i].xmax, 2, 1, of);
        fwrite(&er[i].ymax, 2, 1, of);
        fwrite(&zero, 2, 1, of);
    }
    for (size_t i = 0; i < nlay; i++) {
        fwrite(&lr[i].argb, 4, 1, of);
        fwrite(&lr[i].off, 4, 1, of);
        fwrite(&lr[i].len, 4, 1, of);
    }
    fwrite(g_cmds, 1, g_len, of);
    fclose(of);

    fprintf(stderr,
            "mkemoji-vec: %zu 个码点，命中 %zu，缺 %d；图层 %zu，命令流 %.1f KiB\n",
            ncp, ncp - (size_t)missing, missing, nlay, g_len / 1024.0);
    FT_Done_Face(face);
    FT_Done_FreeType(lib);
    return 0;
}
