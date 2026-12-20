# xime 与 msime 对比：词库、语言模型与用户学习

> 调研日期：2026-12-15。对比对象为 [metasequoiaime/msime](https://github.com/metasequoiaime/msime) 及其
> `dict-v2.1.2` 词库包。本文只记录结构、能力与设计差异，不包含把 msime 词库数据复制进 xime 的方案——
> 两者数据许可不同，见文末「许可与引用」。

## 1. 调研对象与版本

- msime 仓库在调研时的 HEAD：`d2352de`，`crates/engine` 版本 `0.2.0`。
- 词库通过 `resources/*.lock.json` 锁定外部资源包，本次重点查看桌面中文词库 `dict-v2.1.2`：
  - `source.repository`: `metasequoiaime/msime`
  - `source.path`: `resources/dictionary-sources`
  - `source.commit`: `24852caa38e76f316cac69fd3fdba0d428d4d249`
  - `format_version`: `1`
  - `engine_compatibility.dictionary_format`: `1`
- 本地实际下载并统计的文件是 `msime-pinyin.db`（73,891,840 B）和 `msime-english.db`（4,485,120 B），
  其余文件的大小与用途来自 `msime-manifest.json` 与仓库文档。
- 对比基线是 xime `xime-rs/data/`（47.5 MB）以及提交 `6cc7f90` 之后的学习系统实现。

## 2. msime 的词库设计思路

- **引擎不带词库**：`crates/engine` 是纯 Rust 输入引擎，发布时通过 `resources/*.lock.json`
  锁定外部词库/模型包的 URL、SHA-256、大小、版本和上游提交。
- **词库独立发布和更新**：桌面中文词库锁定 `metasequoiaime/msime-dictionary` 的
  `dict-v2.1.2`，首次下载约 320 MB；语言词库（粤语/注音/笔画）锁定 `dict-v2.1.6`；
  神经重排、语法模型等也各自是资源包。
- **运行时按代次准备工作副本**：`user_data/dictionaries/<content_id>/` 是词库工作副本，
  通过 SQLite backup API 生成，再回放用户学习日志；资源目录只读。
- **多方案、多语言**：全拼、双拼、九键、五笔 86/98/新世纪、粤语、注音、笔画、日文、
  韩语、英文分别使用独立文件或表。
- **学习日志是权威数据**：用户选词、用户词、连续选词、错拼等写入学习数据库，词库副本
  可以由日志回放重建——xime 的 `learning.rs` 正是借鉴了这一 journal + replay 思路。

## 3. msime 词库文件清单（dict-v2.1.2）

| 文件 | 实际大小 | 格式 | 内容 / 作用 |
|---|---:|---|---|
| `msime-pinyin.db` | 73,891,840 B（70.5 MiB） | SQLite | 主拼音词库，全拼/双拼/九键/五笔排序共用 |
| `msime-wubi.db` | 142,508,032 B（136 MiB） | SQLite | 五笔 86/98（新版含新世纪 `wubixsj`）码表，准备代次时并入主库副本 |
| `msime-english.db` | 4,485,120 B（4.3 MiB） | SQLite | 英文词表 + 英中/中英释义 |
| `msime-others.db` | 1,323,008 B（1.26 MiB） | SQLite | emoji、颜文字、符号目录 |
| `msime-japanese.dat` | 66,547,565 B（63.5 MiB） | 自定义二进制 `MSJPDT1` | Mozc 日文词条 + 左右上下文连接矩阵 + 字符串池 |
| `msime-bigram.bin` | 12,000,016 B | `MSNG` 二进制 | 100 万条二元语言模型加成 |
| `msime-trigram.bin` | 12,000,016 B | `MSNG` 二进制 | 100 万条三元语言模型加成 |
| `sentence-model.safetensors` | 4,486,280 B | safetensors | 小型神经重排模型（默认关） |
| `msime-cantonese.db` | 7,671,808 B | SQLite | 粤语词库（dict-v2.1.6） |
| `msime-zhuyin.db` | 14,331,904 B | SQLite | 注音词库（dict-v2.1.6） |
| `msime-stroke.db` | 2,441,216 B | SQLite | 笔画词库（dict-v2.1.6） |
| `*.gram`（可选） | 39 / 197 / 380 MiB | Rime octagram | 万象/八股文语法模型，按需下载 |

桌面词库包合计约 **317 MB**（不含语言词库和可选 `.gram`）。

## 4. `msime-pinyin.db` 内部结构

不是一张大表，而是按拼音特征拆成 **184 张表**：

```text
tbl_<音节数 1..7 或 others>_<首字母 23 种>   # 8 × 23 = 184

key    TEXT        -- ni'hao
jp     TEXT        -- nh（简拼）
value  TEXT        -- 你好
weight INTEGER     -- 越大越靠前
+ idx_key_* / idx_jp_*
```

实测统计（`dict-v2.1.2`）：

- 184 张 `tbl_*` 表，共 **953,156 行**
- 唯一 key **797,255** 个，唯一 value **941,307** 个
- 最大表是 `tbl_4_s`，30,328 行
- `quick_parases` 8 行、`sentence_excluded` 86 行、`metadata.format_version = 1`
- 加上 `metadata`、`sqlite_stat1` 等共 188 张表
- 每个文件带 schema 版本检查；更新/换代次时通过 SQLite backup + 日志回放生成可写工作副本

## 5. `msime-english.db` 与其他词库

`msime-english.db`：

- `english_words`：**74,067** 行（含大小写展示形式）
- `en_zh_glosses`：**67,362** 行
- `zh_en_glosses`：**18,474** 行
- `source_notices`：1 行
- 数据来自 SCOWL + ECDICT 等，规模和释义能力都明显大于 xime 的 `en.bin`

其他文件：

- `msime-others.db`：emoji、颜文字、符号目录
- `msime-japanese.dat`：Mozc 日文词条与连接矩阵
- 粤语/注音/笔画词库：各自独立 SQLite
- `msime-wubi.db`：五笔码表，准备代次时并入主词库副本

## 6. msime 语言模型文件

`msime-bigram.bin` / `msime-trigram.bin`：

- 头 16 字节：`MSNG` + version=1 + count + 保留字段
- 后面是升序 `u64` 键（UTF-8 词序列拼 `\0` 后做 FNV-1a 64 位）
- 值为 `f32` 对数加成，直接加到一元词频分上；查不到按 0
- 二元/三元各自独立成表，各 **1,000,000** 条

此外还有：

- `sentence-model.safetensors`：小型神经重排模型，默认关闭
- 可选 Rime octagram `.gram` 语法模型包

## 7. 用户学习：`msime_user.db`

msime 的用户学习数据保存在 SQLite（非 iOS 为 WAL）中，约 16 张表，是学习数据的权威来源；
词库工作副本可由日志回放重建。主要表/能力包括：

- `user_dictionary_operations`：用户加词、删词、调权
- `candidate_selection_state`：选中计数调频
- `fixed_candidate_positions` / `pinned_candidates`：固定/置顶候选
- `pick_transitions`：连续选词对、五笔连续上屏成词
- `personal_bigram` / `personal_trigram`：个人 n-gram
- `pinyin_typo_counts` / `shuangpin_typo_counts`：错拼纠错学习
- 快捷短语槽位、同步时钟等

周边能力：

- 词库分组：最多 32 组、每组 5 万条
- 导入搜狗细胞词库
- 云端/WebDAV 同步；协议见 msime 仓库的 `docs/learning-sync.md`（`msime-learning-sync` v1，
  含密文信封、时间戳合并规则、重置屏障、防回滚等设计）

## 8. msime vs xime 对比

| 维度 | msime（dict-v2.1.2） | xime（当前实现） |
|---|---|---|
| 主中文词库 | `msime-pinyin.db`，SQLite，70.5 MiB，184 张表，953,156 行 / 941,307 唯一词形 | `dict.bin`，`XIMEIM01` 定长二进制，11.0 MB，**352,286 词条** |
| 索引/查找 | 每表 `key`/`jp` 两个 SQLite B-tree 索引，B-tree 定位 | 按拼音字节序排列的定长表，二分行界 + 同 key 连续顺扫；零解析 mmap/`include_bytes!` |
| 同音词容量 | 表内自然存储大量同音词 | 每个 key 有固定候选窗口上限（词 6 条、单字 20 条，超出截断） |
| 简拼 | 每个音节表直接存 `jp` 并建索引 | `dict.bin` 内有简拼区（32,000 条 `INI_SIZE=8` 索引） |
| 语言模型 | `msime-bigram.bin` + `msime-trigram.bin` 各 100 万条，u64 哈希键 + f32；另有神经重排与 `.gram` | 单个 `ngram.bin` 25.3 MB（351,303 词形 / 1,267,121 二元 / 1,213,925 三元），KN 平滑、i16 量化、带前向后继区间索引 |
| 词形映射 | 词条直接按字符串查哈希，无需单独映射 | `val_map.bin` 1.4 MB：词条 id → 词形 id |
| 英文 | `msime-english.db` 4.5 MB：74,067 词 + 67,362/18,474 释义 | `en.bin` 136 KB：10,000 词；无释义、无英文纠错 |
| Emoji/符号 | `msime-others.db` 1.3 MB，SQLite 文本目录 | `emoji-vec.bin` 1.4 MB 矢量路径（主）+ `emoji.bin` 3.2 MB 位图（回退）+ keys/vs16 约 93/0.8 KB；全部烘焙，不依赖系统 emoji 字体 |
| 简繁转换 | 走 OpenCC 等外部资源/词库 | `zh.bin` 294 KB 内置简繁表 |
| 多方案 | 五笔 142 MB、日文 66 MB、粤语 7.7 MB、注音 14 MB、笔画 2.4 MB，另有双拼/九键 | 只做拼音 + 英文补全 + emoji；无五笔/注音/粤语/日文/笔画 |
| 用户学习 | `msime_user.db` SQLite：调频、删词、个人词、个人 bigram/trigram、错拼统计、固定/置顶、快捷短语、分组、同步 | `learning.tsv` 追加式 journal + replay：选词提频（次数 + 7 天半衰期）、个人 bigram/trigram（10 秒窗口）、用户词增删、错拼学习（`Y` 确认 / `N` 拒绝 / `S` 原样抑制 + 30 天衰减与硬护栏）、`flock` 并发与快照压缩；无固定候选、快捷短语、分组、同步 |
| 更新方式 | 独立资源包 + lock 文件（URL/大小/SHA-256）+ 运行期下载校验 + 内容寻址代次目录 | 构建期 `gen-data.sh` 烘焙进 `data/*.bin`；加词改 `extra-words.txt` 后重建，无运行期词库更新 |
| 体积与依赖 | 桌面包 ~317 MB + 可选语言包/模型；依赖 `rusqlite`（bundled SQLite） | `data/` 全目录 47.5 MB；运行期只读 mmap 数据（或 `--features embed-data` 内嵌），无 SQLite、无新增运行时依赖 |
| 典型定位 | 多语言、多方案、跨平台、需要词典更新/学习同步 | Wayland 原生、轻量、单机中文/英文拼音输入法 |
| 数据许可 | 混合且义务较重：主库 rime-ice GPL-3.0、万象权重 CC-BY-4.0、n-gram 计数 CC-BY-SA-4.0、英文 GPL-3.0/SCOWL、日文 Mozc BSD/IPAdic、五笔 Apache-2.0/LGPL/GPL 等 | 构建源主要是 pinyin-data/phrase-pinyin-data MIT、THUOCL MIT、jieba 词频、维基 dump CC-BY-SA-4.0 等，整体更简单 |

## 9. xime 已吸收的 msime 设计（当前实现）

提交 `6cc7f90`（分支 `skyitachi/eval-gpui-replace-slint`）把 `history.rs` 升级为
`xime-rs/crates/xime-core/src/learning.rs`，对应 msime 的 journal + replay 核心思想，
但用无依赖纯文本 TSV 实现，保持 xime 纯 Rust、无 SQLite 的路线。

### 9.1 日志与回放

- 路径：`$XDG_STATE_HOME/xime/learning.tsv`（默认 `~/.local/state/xime/learning.tsv`）
- 事件行：
  - `P ts key text`：选中候选上屏（携带当时拼音串）
  - `U ts key text weight`：用户词 upsert
  - `D ts key text`：用户词删除墓碑
- 压缩快照行：`A` 选词统计、`B`/`T` 个人 bigram/trigram、`Q` 连续选词对、`U` 当前有效用户词
- 达到 2 万条选词事件后压缩；追加与压缩通过 `learning.lock` 的 `flock` 串行化，
  压缩先重放磁盘再写临时文件 + rename 原子替换
- 旧版 `history.tsv`（两种旧格式）首次启动自动迁移为 `learning.tsv` 快照，
  原文件改名 `history.tsv.migrated`

### 9.2 排序与学习行为

- 选词提频：`min(0.35, log10(1 + count * decay) * 0.15 + 0.06 * decay)`，
  其中 `decay = 0.5^(距上次天数 / 7)`
- 个人上下文：两次选词间隔 `≤ 10s` 时记录 bigram/trigram 与连续选词对；
  下次对候选加 `min(0.12, log10(1 + 次数) * 0.04)`，trigram 权重为 bigram 的 2 倍，
  与选词提频合并后仍封顶 `0.35`
- 用户词：`U`/`D` 回放后合并进 `dict::exact_into` / `prefix_into`，默认权重 `1000000`
- 关闭开关：`XIME_LEARNING=off` / `XIME_HISTORY=off` 只关闭自动 `P` 记录，
  已有日志读取与手动用户词仍可用

### 9.3 CLI 与验证

- CLI：`--add-word KEY VALUE [WEIGHT]`、`--del-word KEY VALUE`、`--history`、`--clear-history`、
  `--clear-typos`、`--unsuppress-typo INPUT`
- 测试与评估：
  - `crates/xime-core/tests/learning_e2e.rs`：迁移、压缩回放、8 进程并发追加、
    `XIME_LEARNING=off`、密码框 `sensitive=true` 不记录、错拼确认/拒绝/抑制/
    `XIME_TYPO_LEARNING=off|shadow`
  - `crates/xime-core/examples/eval_learning.rs`：`static` 基线与指定日志对比、
    `online` 在线学习曲线（支持 `pick` / `raw` / `check` 动作与错拼指标）
  - `cargo test --workspace`：247 项通过（91 + 137 + 11 + 8，另含文档测试 0 项）

### 9.4 错拼学习（已从 msime 借鉴并落地）

- 沿用 `learning.tsv` v1，新增 `Y`（确认错拼）、`N`（拒绝首位纠错）、`S`（原样上屏抑制）、
  `X`（解除抑制墓碑）事件与 `W`/`Z` 压缩快照；`# xime-learning v1` 头不变，旧版可忽略新行。
- `engine.rs`/`fuzzy.rs` 为模糊音与编辑距离 1 修复候选携带 `TypoTag`（类型 + 替换位置），
  `session.rs` 统一收口选词（`pick_engine`）与原样提交（`raw_commit_engine`），
  `dict.rs` 零改动。
- 调价保持静态基线（模糊音 2.0 / 修复 4.0）不变：30 天半衰期、拒绝权重 2 倍于接受，
  折扣硬下限 1.0 / 2.6；连续拒绝且无接受时局部屏蔽变体；单音节模糊音不打折、
  双字母修复不学习、字面首选在重排中受保护。
- `XIME_TYPO_LEARNING=on|shadow|off` 控制错拼学习；`shadow` 只记账不影响排序与抑制。
- 未移植的回删改写（Backspace-Retype）隐式纠错学习留待后续按真实语料评估。

## 10. 对比进度与尚未移植的部分

### 已完成

- [x] msime 词库文件/格式/规模调研与对比（本文第 1–8 节）
- [x] 吸收 journal + replay 思路，落地 xime 用户学习日志、压缩、并发与迁移
- [x] 选词提频、个人 bigram/trigram、用户词增删及 CLI/测试/评估器
- [x] 错拼学习（借鉴 `pinyin_typo_counts` + 原样上屏抑制）：`Y/N/S/X/W/Z` 日志事件、
  动态调价、局部屏蔽与防劫持护栏、shadow 模式和测试/评估器指标

### 未完成 / 差距

- [ ] **尚未做 xime 与 msime 的同语料候选效果基准对比**：
  当前 `eval_learning` 只比较「xime 空基线 vs xime 学习后」，没有驱动 msime 引擎跑同一套语料。
- [ ] **回删改写（Backspace-Retype）隐式错拼学习**：目前只覆盖显式接受/拒绝/原样提交，
  有意暂不纳入高噪声回删手势。
- [ ] **固定/置顶候选**：msime 的 `fixed_candidate_positions` / `pinned_candidates` 尚未实现。
- [ ] **连续选词成词/联想**：xime 已在 `learning.tsv` 记录 `Q` 连续选词对，但尚未用于联想候选
  （联想本身见 [`xime-association.md`](../xime-association.md)）。
- [ ] **快捷短语**：尚未实现。
- [ ] **词库分组与导入**：msime 的分组、搜狗细胞词库导入尚未实现。
- [ ] **学习数据同步**：msime 的 `msime-learning-sync` v1 / WebDAV / 云端同步尚未实现；
  xime 定位单机，优先级较低。
- [ ] **多方案与模型扩展**：五笔/注音/粤语/日文/笔画、神经重排、octagram 语法模型未覆盖。

## 11. 许可与引用

### 许可注意

- msime 词库是混合许可：主拼音库涉及 rime-ice（GPL-3.0）、万象权重（CC-BY-4.0）、
  n-gram 计数（CC-BY-SA-4.0），英文涉及 GPL-3.0/SCOWL，日文涉及 Mozc BSD/IPAdic，
  五笔涉及 Apache-2.0/LGPL/GPL 等。
- 因此不能把 `msime-pinyin.db` 等数据直接搬进 xime 仓库分发；借鉴其日志格式、回放机制与
  功能设计不受影响，若要引入具体词条数据需要按来源拆分并单独处理许可义务。
- xime 现有数据源见根 `README.md`「协议与数据来源」一节。

### 参考来源

- [metasequoiaime/msime](https://github.com/metasequoiaime/msime)
- [msime docs/data-formats.md](https://github.com/metasequoiaime/msime/blob/main/docs/data-formats.md)
- [msime docs/learning-sync.md](https://github.com/metasequoiaime/msime/blob/main/docs/learning-sync.md)
- [msime resources/desktop-dictionary.lock.json](https://github.com/metasequoiaime/msime/blob/main/resources/desktop-dictionary.lock.json)
- [msime-dictionary dict-v2.1.2 release](https://github.com/metasequoiaime/msime-dictionary/releases/tag/dict-v2.1.2)
- 本地实测文件（临时目录，不随仓库分发）：
  `/tmp/msime-data/msime-pinyin.db`、`/tmp/msime-data/msime-english.db`、
  `/tmp/msime-manifest.json`

### 本地统计复现

```sh
# 主拼音库表数与行数
sqlite3 msime-pinyin.db \
  "SELECT count(*) FROM sqlite_master WHERE type='table' AND name LIKE 'tbl_%';"

# 逐表行数汇总（184 张 tbl_*）
sqlite3 msime-pinyin.db \
  "SELECT sum(n) FROM (SELECT count(*) AS n FROM tbl_1_a);" # 其余表同理

# 英文库表行数
sqlite3 msime-english.db \
  "SELECT 'english_words', count(*) FROM english_words
   UNION ALL SELECT 'en_zh_glosses', count(*) FROM en_zh_glosses
   UNION ALL SELECT 'zh_en_glosses', count(*) FROM zh_en_glosses;"
```
