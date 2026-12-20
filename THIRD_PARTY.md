# 第三方来源与许可

xime 的**源代码、脚本与构建工具**以根目录 `LICENSE` 的 MIT 协议发布（该文件只含标准
MIT 正文，GitHub 才能自动识别）；下列数据与图形不在 MIT 覆盖范围内。
仓库里还包含一批从第三方数据/字体烘焙而来的**数据文件**（`xime-rs/data/*.bin`、
`wayland-ime/src/dict_gen.h`），它们各随上游的许可，不由 MIT 覆盖。本文件逐项列出
来源、署名与义务。

## 词库与语言模型数据

| 数据文件 | 内容 | 上游 / 来源 | 许可与义务 |
|---|---|---|---|
| `data/dict.bin` 及 C 版 `src/dict_gen.h` | 词条、读音、词频 | [mozillazg/pinyin-data](https://github.com/mozillazg/pinyin-data) © 2016 mozillazg；[mozillazg/phrase-pinyin-data](https://github.com/mozillazg/phrase-pinyin-data) © 2017 mozillazg；[fxsjy/jieba](https://github.com/fxsjy/jieba) © 2013 Sun Junyi；[hermitdave/FrequencyWords](https://github.com/hermitdave/FrequencyWords) © 2016 Hermit Dave；[thunlp/THUOCL](https://github.com/thunlp/THUOCL) © THUNLP | MIT |
| 同上 | 维基百科当期词频、邻接二元/三元计数（`data/dict.bin`、`data/ngram.bin`、`data/val_map.bin` 及其衍生的 `wayland-ime/src/dict_gen.h`） | 中文维基百科条目文本（2026-11 dump），统计自 [Wikimedia dumps](https://dumps.wikimedia.org/zhwiki/)，只保留词频与 n-gram 概率，不分发原文 | [CC BY-SA 4.0](https://creativecommons.org/licenses/by-sa/4.0/)，署名「中文维基百科贡献者」；上述数据文件整体按 CC BY-SA 4.0 分发 |
| `data/zh.bin`、`data/hant-chars.txt` | 简繁转换表 | 构建期由 [OpenCC](https://github.com/BYVoid/OpenCC) 生成 | Apache-2.0（生成物沿用） |
| `data/en-words.txt`、`data/en.bin` | 英文补全词表 | 由 `hermitdave/FrequencyWords` 整理 | MIT |
| `tools/extra-words.txt`、`tools/extra-words-rime.txt` | 人工补充词与词频修正 | 本项目作者编写；部分参考 Rime 社区词表 | MIT |

说明：`msime-dictionary`（metasequoiaime）的数据**不在**本仓库及任何发布产物中。
`tools/msime2txt.py` 只是可选的本地导入脚本，默认关闭（需显式 `XIME_USE_MSIME=1`），
其导出的词库为混合许可（含 GPL-3.0 / CC-BY-4.0 / CC-BY-SA-4.0 等），不得混入发布构建。

## 字形与 Emoji

| 数据文件 | 内容 | 上游 / 来源 | 许可与义务 |
|---|---|---|---|
| `data/atlas.bin` | 18px 汉字点阵图集 | 构建期由 `tools/mkfont-ft` 从系统字体烘焙；本次发布使用 **Noto Sans CJK** | [SIL Open Font License 1.1](https://openfontlicense.org/)（字形点阵衍生自字体，随字体许可；不单独再分发字体文件） |
| `data/emoji.bin` | 彩色 emoji 位图图集 | 构建期由 `tools/mkemoji` 从 **Noto Color Emoji** 烘焙 | SIL Open Font License 1.1 |
| `data/emoji-vec.bin` | 矢量彩色 emoji 轮廓与调色板 | 构建期由 `tools/mkemoji-vec` 从 **Twemoji Mozilla**（[mozilla/twemoji-colr](https://github.com/mozilla/twemoji-colr)）烘焙 | [CC BY 4.0](https://creativecommons.org/licenses/by/4.0/)，图形 © Twitter, Inc and other contributors / [jdecked/twemoji](https://github.com/jdecked/twemoji) |

## 协议与第三方代码

| 内容 | 来源 | 许可 |
|---|---|---|
| `*/proto/*.xml`（`input-method-unstable-v1`、`text-input-unstable-v3`、`input-method-unstable-v2`、`virtual-keyboard` 等） | [wayland-protocols](https://gitlab.freedesktop.org/wayland/wayland-protocols) | MIT |
| `wayland-ime/third_party/stb_truetype.h` | [nothings/stb](https://github.com/nothings/stb) | MIT / Public Domain |
| `fcitx5-preedit-fix/*.patch` | 针对 fcitx5 的补丁，非 xime 代码 | 沿用 fcitx5 的 LGPL-2.1+ |
| Rust 依赖（`libc`、`zbus`、`futures-lite`、`slint`、`x11rb`、`tiny-skia`、`wayland-*` 等） | crates.io，见 `Cargo.lock` | 各自 crate 的 MIT / Apache-2.0 / MPL-2.0 等；以 `Cargo.lock` 与发布二进制的第三方声明为准 |

## 打包

Debian 包的 `usr/share/doc/xime/copyright`（源文件 `xime-rs/packaging/copyright`）
是本文件的打包形式，两者如有出入以本文件为准。
