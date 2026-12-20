# xime 错拼学习（Typo Learning）设计方案

> 设计产出：agy（2026-12-15），已由 Claude 对照仓库代码核对。
> 状态：Phase 0–2 已实现（`fuzzy.rs` / `engine.rs` / `learning.rs` / `session.rs` / `fcitx_dbus.rs` / CLI / 测试 / 评估器），Phase 3 增强项待定。

以下为 **xime 错拼学习 / 纠错反馈（Typo Learning）** 的完整可执行设计方案。本方案基于当前仓库实读结果（[fuzzy.rs](../../xime-rs/crates/xime-core/src/fuzzy.rs)、[engine.rs](../../xime-rs/crates/xime-core/src/engine.rs)、[learning.rs](../../xime-rs/crates/xime-core/src/learning.rs)、[session.rs](../../xime-rs/crates/xime-core/src/session.rs)、[dict.rs](../../xime-rs/crates/xime-core/src/dict.rs)、[msime-comparison.md](../../docs/msime-comparison.md)），并对照参考了 msime 的实现（`/tmp/msime-inspect/repo` 中的 `typo_profile.rs`、`typos.rs`、`quanpin/typo_edges.rs`、`session/learning.rs`、`ordering.rs`）。

设计约束：**零新增依赖、保持现有 229 项测试与默认行为零退化、严格隔离历史提频与错拼学习**。

---

## 0. 背景与关键架构前提

对比 msime 与 xime 当前实现，有三个必须先对齐的工程事实，直接决定后续数据结构与接入边界：

1. **xime 近似匹配的网格形态非常克制**：在 [engine.rs:260-302](../../xime-rs/crates/xime-core/src/engine.rs#L260-L302) 中，`for_each_variant`（方言模糊音，`FUZZY_PENALTY = 2.0`）与 `for_each_repair` / `for_each_tail_repair`（编辑距离 1 修复，`REPAIR_PENALTY = 4.0`）产出的边**恒消费整个剩余串（`to: len`）**。这意味着任意解码路径上**至多包含 1 条**近似匹配边，无需像 msime 那样为整句追踪多段对齐数组，只需在路径与候选上携带一个 `Option<TypoTag>`（8 字节、`Copy`、零堆分配）。
2. **`Engine` 的内存尺寸有硬测试约束**：[engine.rs:862-869](../../xime-rs/crates/xime-core/src/engine.rs#L862-L869) 断言 `size_of::<Engine>() <= 128` 且 `Engine::new()` 零容量分配。当前 `Engine` 占 104 字节（`4 × 24B + 1B + 7B padding`），剩余空间仅 24 字节，新增来源元数据必须精打细算。
3. **两套计分尺度不同**：msime 的错拼基价在 `20~24`（乘 `0.25` 折扣后 `5~6`），而 xime 全程采用 **`-log10` 概率代价**（[engine.rs:55](../../xime-rs/crates/xime-core/src/engine.rs#L55) `LOG_TOTAL = 10.0`，词频差 10 倍 = 代价差 `1.0`；[fuzzy.rs:67-69](../../xime-rs/crates/xime-core/src/fuzzy.rs#L67-L69) 明确记录 `REPAIR_PENALTY < 3.5` 时 `nh` 会被「你」劫持而压过简拼「你好」）。因此不能照搬 msime 数值，必须按 `log10` 尺度标定下限与护栏。

---

## 1. 用户实际错拼 / 纠正行为的定义与记录

借鉴 msime（`pinyin_typo_counts` 接受计数 + `shuangpin_typo_counts` 拒绝计数 + `pinyin_autocorrect_suppressions` 原样上屏抑制），把 xime 中的纠错反馈收敛为**三类明确、低噪声的用户行为事件**，并明确排除高噪声手势：

### 1.1 候选来源分类

每条候选在解码产出时标记其来源 `Option<TypoTag>`：
- `None`（字面候选）：来自 `dict::exact_into`、`dict::initials_into`、`dict::prefix_into`、码位直输 `u4f60`、或 emoji。
- `Some(TypoTag)`（近似候选）：路径末端经过了 `fuzzy.rs` 的某次单音节替换，携带：
  - `typed`：原输入中被替换的片段（`&input[typed_start..typed_end]`）
  - `intended`：替换成的合法目标音节（来自 [fuzzy.rs:23](../../xime-rs/crates/xime-core/src/fuzzy.rs#L23) `SYLLABLES` 静态表）
  - `kind: TypoKind`：`Fuzzy`（方言模糊音）、`Transpose`（相邻颠倒）、`Neighbor`（QWERTY 邻键替换）、`Substitute`（非邻键单字母替换）、`InsertDel`（漏打/多打一字母）

### 1.2 三类学习事件定义

| 行为类型 | 触发条件（全部满足才记录） | 记录内容 | 语义与作用 |
|---|---|---|---|
| **1. 确认错拼（Accept）** | 1. 中文组字态发生**显式选词上屏**（空格、DBus/IBus 回车、数字 1–9、标点顶字、Shift+大写顶字、fcitx5 鼠标点击 `select_candidate`、`commit_current`）<br>2. 所选候选 `origins[idx]` 为 `Some(tag)`<br>3. `tag` 通过合法性校验（见 §5.2，且 `Repair` 要求 `typed.len() >= 3`）<br>4. 非密码框、学习与错拼开关开启 | 写错拼接受事件 `Y`：`(kind, typed, intended)`；<br>同时 `P` 选词事件写入**修复后的规范拼音**（见 §1.3） | 确认用户习惯把 `typed` 打成 `intended`，后续对同对适度折减惩罚 |
| **2. 显式拒绝首位纠错（Reject）** | 1. 同一批显式选词上屏路径<br>2. **当前第 0 位候选 `origins[0]` 为 `Some(top_tag)`**（即默认空格首选是纠错/模糊音结果）<br>3. 用户选了 `idx > 0` 的候选，且 `origins[idx]` 为 `None`（字面候选）或与 `top_tag` 不同的 `(typed, intended)` | 写错拼拒绝事件 `N`：`(top_tag.kind, top_typed, top_intended)`；<br>`P` 正常记录所选字面候选 | 用户主动绕开首位纠错改选字面词，说明该对存在误纠，抵消折扣并加罚 |
| **3. 原样上屏抑制（Suppress）** | 1. 当前组字态存在**至少一条** `origins[i].is_some()` 且修复后拼音 `!= input` 的候选<br>2. 用户执行**原样提交拉丁串**（当前为 Wayland `key_zh_with(..., enter_raw = true)` 的 `KS_RETURN`；DBus/IBus 预留 `raw_commit_engine` 钩子）<br>3. `input` 长度 `2..=32` 且纯 `[a-z]` | 写抑制事件 `S`：`input`（整串原输入）；<br>**不写 `P` 选词事件** | 用户明确想打原串（如 `wifi`/`sudo`/`shabg`），后续精确输入该串时不再触发 `fuzzy`/`repair` |

### 1.3 明确不记录的场景（防噪声污染）

- **`Esc` 放弃、`FocusOut`/`Reset` 清空**：用户未表态，不计 Accept、Reject 或 Suppress。
- **Shift 单击切换中英带出残串**（[session.rs:957](../../xime-rs/crates/xime-core/src/session.rs#L957) `toggle_keep_leftover`）：多数是忘记切英文的误打，**不触发 `S` 抑制**，避免把正常拼音串永久抑制。
- **密码框（`st.sensitive == true`）、英文模式（`EnEngine`）、码位直输、emoji 候选**：完全跳过。
- **单音节 `Fuzzy` 与双字母 `Repair`**：单音节（如 `si`）不学习/不打折；双字母 `Repair`（如 `nh`/`zg`）不学习/不打折，彻底守住单字首选与简拼。
- **「回删改写（Backspace-Retype）」隐式纠错**：例如 `nihap → BS → o → nihao`。因难以区分「打错回删」与「中途改意（`nihao → BS → i → nihai`）」，**Phase 1/2 不纳入**；仅作为 Phase 3 可选实验项（且届时必须要求删前尾部非合法音节、单次编辑距离 = 1、同一组字周期内无 Esc/失焦）。

### 1.4 防止与现有历史提频互相污染的硬约定

1. **规范化 `P` 的拼音键**：当用户选中 `nihap → 你好`（修复为 `nihao`）时，写入 `P` 事件的 `key` 为修复后的规范拼音 `nihao` 而非错拼串 `nihap`。这样 `Q`（连续选词对，[learning.rs:231](../../xime-rs/crates/xime-core/src/learning.rs#L231)）未来用于自动成词/联想时，绝不会生成带错拼键的垃圾词条。
2. **绝不把错拼写入 `user_words`（`U`）**：用户词权重 `USER_FREQ = 1_000_000` 会直接覆盖词库排序并绕过衰减与抑制，错拼学习只在 `Decoder` 近似边惩罚上生效。
3. **两层信号不互写**：`picks`/`bigrams`/`trigrams` 永远只描述「选哪个词」，错拼表永远只描述「键入错音节的概率与纠错信任度」。

---

## 2. 日志事件格式扩展与兼容性设计

### 2.1 向后与向前兼容策略

查看 [learning.rs:30](../../xime-rs/crates/xime-core/src/learning.rs#L30) 与 [learning.rs:382](../../xime-rs/crates/xime-core/src/learning.rs#L382)：现有日志头为 `# xime-learning v1`，且 `apply_line` 对未知首列已有 `_ => {}` 静默跳过分支。

因此**保持文件头 `# xime-learning v1` 不变**，沿用单字母标签风格扩展 6 种行类型，无需新建第二个状态文件，也无需版本迁移脚本：

### 2.2 新增行格式定义（TAB 分隔，UTF-8 纯文本）

| 类型 | 用途 | 格式 | 字段说明与校验 |
|---|---|---|---|
| `Y` | 追加：确认错拼 | `Y\t<ts>\t<kind>\t<typed>\t<intended>` | `ts: u64`；`kind ∈ {f,t,n,s,i}`；`typed`/`intended` 纯 `[a-z]`、`1..=6` 且通过 `is_valid_typo_pair` |
| `N` | 追加：拒绝首位纠错 | `N\t<ts>\t<kind>\t<typed>\t<intended>` | 同上，对应 `rejected += 1` |
| `S` | 追加：原样上屏抑制 | `S\t<ts>\t<input>` | `input` 纯 `[a-z]`、`2..=32`，对应 `commits += 1` |
| `X` | 追加：解除抑制墓碑 | `X\t<ts>\t<input>` | CLI `--unsuppress-typo` 写入，回放时删除 `suppressed[input]` |
| `W` | 压缩快照：错拼对聚合 | `W\t<last>\t<accepted>\t<rejected>\t<kind>\t<typed>\t<intended>` | 聚合多条 `Y`/`N`；`accepted`/`rejected` 封顶 `1000`，均为 0 的行丢弃 |
| `Z` | 压缩快照：抑制项聚合 | `Z\t<last>\t<commits>\t<input>` | 聚合多条 `S`/`X`；`commits ∈ 1..=1000` |

`kind` 单字符编码：`f` = `Fuzzy`、`t` = `Transpose`、`n` = `Neighbor`、`s` = `Substitute`、`i` = `InsertDel`。

示例片段：
```tsv
# xime-learning v1
P	1700000100	nihao	你好
Y	1700000100	n	hap	hao
N	1700000150	f	si	shi
S	1700000200	shabg
```

压缩后快照顺序（在 [learning.rs:430](../../xime-rs/crates/xime-core/src/learning.rs#L430) `snapshot_lines` 中追加）：
`# xime-learning v1` → `A` → `B` → `T` → `Q` → `U` → **`W`（按 `(typed, intended)` 字典序）** → **`Z`（按 `input` 字典序）**。保证重放与快照严格幂等。

### 2.3 压缩、旧数据迁移与降级行为

- **压缩计数**：`Y`/`N`/`S`/`X` 同样计入 `State::events`（触发阈值维持 `COMPACT_AT = 20000`），避免纯错拼/抑制事件导致日志无界膨胀。压缩时先修剪超上限的 `W`/`Z` 条目，并清理已过期的低频抑制项（见 §3.3）。
- **旧 `history.tsv` 迁移**：`parse_legacy_history` 逻辑不变，迁移后 `TypoState` 为空。
- **现有 `learning.tsv v1` 升级**：原文件无 `Y/N/S/X/W/Z`，直接无缝加载。
- **降级到旧版 `xime`**：旧版 `apply_line` 通过 `_ => {}` 忽略新行，启动与现有 `P/U/D/A/B/T/Q` 全部正常；**需在变更说明中明确**：若降级后在旧版触发了 20,000 次压缩，旧版重写快照会丢弃它不认识的 `W/Z/Y/N/S/X` 行（与 msime `data-formats.md` 宽松读取的降级语义一致）。

---

## 3. 状态结构、评分 / 惩罚公式、衰减上限与防劫持约束

### 3.1 内存状态结构（嵌入 `learning::State`）

借鉴 msime `typo_profile.rs:25` 的**双层 `HashMap`**，保证热路径按 `(&str, &str)` 查询时**零堆分配**：

```rust
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum TypoKind {
    Fuzzy = 0,      // 方言模糊音 (si -> shi)
    Transpose = 1,  // 相邻颠倒 (sahng -> shang)
    Neighbor = 2,   // QWERTY 邻键替换 (hap -> hao)
    Substitute = 3, // 非邻键单字母替换
    InsertDel = 4,  // 漏打/多打一字母
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct TypoStat {
    accepted: u16, // 饱和上限 MAX_TYPO_COUNT = 1000
    rejected: u16, // 饱和上限 MAX_TYPO_COUNT = 1000
    last: u64,     // 最近一次接受/拒绝的 Unix 秒
    kind: u8,      // 对应 TypoKind
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct SuppressStat {
    commits: u16,  // 1..=1000
    last: u64,     // 最近一次原样上屏的 Unix 秒
}

#[derive(Default)]
struct TypoState {
    /// typed -> intended -> TypoStat（热路径零分配查询）
    pairs: HashMap<String, HashMap<String, TypoStat>>,
    /// 整串输入 -> 抑制计数与时间
    suppressed: HashMap<String, SuppressStat>,
    /// pairs 总条目数（O(1) 判容量与淘汰）
    pair_count: usize,
}
```

另设一个模块级无锁标志 `static HAS_TYPO_STATE: AtomicBool = AtomicBool::new(false);`：当 `pair_count == 0 && suppressed.is_empty()` 时为 `false`，解码热路径完全跳过加锁与查表。

### 3.2 评分 / 惩罚公式与衰减

保持未学习时的基础惩罚与现有 [fuzzy.rs:64-69](../../xime-rs/crates/xime-core/src/fuzzy.rs#L64-L69) **完全一致**（`FUZZY_PENALTY = 2.0`、`REPAIR_PENALTY = 4.0`），确保零历史时 100% 行为不变。

#### (1) 时间衰减
错拼习惯比临时选词热词稳定，采用 **30 天半衰期**（`TYPO_HALF_LIFE_SECS = 30.0 * 86400.0`）：
$$\text{decay} = \begin{cases} 1.0, & \text{last} = 0 \\ 0.5^{\frac{\max(0,\; \text{now} - \text{last})}{30 \times 86400}}, & \text{last} > 0 \end{cases}$$
$$a_{\text{eff}} = \text{accepted} \cdot \text{decay}, \qquad r_{\text{eff}} = \text{rejected} \cdot \text{decay}$$

#### (2) 净证据与双向调价
遵循「宁可少纠、绝不错纠」原则，设定拒绝权重 `REJECT_WEIGHT = 2.0`（1 次拒绝抵消 2 次接受）：

- **局部屏蔽判定（硬跳过该变体）**：
  若 $r_{\text{eff}} \ge 3.0$ 且 $a_{\text{eff}} < 0.5$（即连续多次误纠被用户手动绕过，且几乎未被接受过），`typo_penalty` 返回 **`None`**，解码器直接跳过该 `(typed, intended)` 变体，不向网格注入该边。
- **正向折扣（当 $a_{\text{eff}} > 2.0 \cdot r_{\text{eff}}$ 且允许打折时）**：
  $$\text{net} = a_{\text{eff}} - 2.0 \cdot r_{\text{eff}}, \qquad \text{ratio} = \min\!\left(\frac{\ln(1 + \text{net})}{3.0},\; 1.0\right)$$
  - `Fuzzy`（基价 `2.0`，最大折扣 `1.0`，硬下限 **`FUZZY_FLOOR = 1.0`**）：
    $$\text{pen} = 2.0 - 1.0 \cdot \text{ratio} \in [1.0,\; 2.0]$$
    曲线验证：`net=1 → 1.77`，`net=3 → 1.54`，`net=10 → 1.20`，`net≥20 → 1.00`（饱和）。精确匹配始终保有至少 `1.0`（相当于 10 倍词频）的结构优势。
  - `Repair`（基价 `4.0`，仅 `typed.len() >= 3` 允许打折，最大折扣 `1.4`，硬下限 **`REPAIR_FLOOR = 2.6`**）：
    $$\text{pen} = 4.0 - 1.4 \cdot \text{ratio} \in [2.6,\; 4.0]$$
    曲线验证：`net=1 → 3.68`，`net=3 → 3.35`，`net=10 → 2.88`，`net≥20 → 2.60`（饱和），且始终高于 `INITIALS_PENALTY = 2.0` 与 `PARTIAL_BASE = 2.0`。
- **负向拒绝加罚（当 $r_{\text{eff}} > 0$ 且 $a_{\text{eff}} \le 2.0 \cdot r_{\text{eff}}$）**：
  $$\text{excess} = 2.0 \cdot r_{\text{eff}} - a_{\text{eff}}, \qquad \text{sur\_ratio} = \min\!\left(\frac{\ln(1 + \text{excess})}{2.0},\; 1.0\right)$$
  - `Fuzzy`：$\text{pen} = 2.0 + 1.5 \cdot \text{sur\_ratio} \in [2.0,\; 3.5]$
  - `Repair`：$\text{pen} = 4.0 + 2.0 \cdot \text{sur\_ratio} \in [4.0,\; 6.0]$

#### (3) 整串抑制有效期
- `commits >= 2`：持久生效（直到被 LRU 淘汰或用户显式清除）。
- `commits == 1`：自 `last` 起 **90 天**内生效（`SUPPRESS_SINGLE_TTL_SECS = 90 * 86400`），避免某一次偶发误按回车永久锁死该串纠错，同时保证短期内即刻响应。

### 3.3 六道防劫持约束（硬护栏）

1. **单音节免折护栏**：当 `engine.rs:135` 判定 `single == true`（如 `si`/`ni`/`yi`）时，`allow_discount = false`，**严禁对 `FUZZY_PENALTY` 打折**（拒绝加罚与抑制仍可生效）。杜绝用户多次接受 `sijian → 时间` 后，单打 `si` 被高频字「是」劫持「四」。
2. **双字母简拼硬保护**：`Repair` 仅在 `typed.len() >= 3` 时允许学习与打折；双字母 `Repair` 恒保持 `REPAIR_PENALTY = 4.0`，绝对保护 `nh → 你好`、`zg → 这个`。
3. **`rerank` 字面首选保护护栏**：在 [learning.rs:747](../../xime-rs/crates/xime-core/src/learning.rs#L747) 重排阶段，若重排前 `cands[0]` 是字面候选（`origins[0].is_none()`），则任何 `origins[i].is_some()` 的纠错/模糊音候选即使在 `picks` 中获得最大 `+0.35` 提频，也**不得排到该字面首选之前**（在排序键上把纠错候选的最小重排代价钳位到 `>= literal_top0_after_rerank + 1e-4`）。防止「历史提频 + 错拼折扣」叠加把正常输入翻车。
4. **状态写入白名单校验**：借鉴 msime `typo_profile.rs:630`，所有 `Y`/`N`/`W` 在写入和回放时必须通过 `fuzzy::is_valid_typo_pair(kind, typed, intended)` 校验（`intended` 必在 `SYLLABLES` 中、`typed != intended`、确属对应方言替换或编辑距离 1），拒绝脏日志注入任意映射。
5. **容量封顶与新项保护**：`MAX_TYPO_ENTRIES = 1024`、`MAX_SUPPRESS_ENTRIES = 1024`，单计数器封顶 `1000`。满表淘汰时按「`(accepted + rejected)` 最小 → `last` 最旧」删除，且排除当次刚写入的键（避免新条目刚入表就被立刻删掉）。
6. **不写 `user_words`**：再次强调，错拼对永远不进入 `dict.rs` / `user_words`，确保权重可控、可衰减、可一键关闭。

---

## 4. 各模块接入点与最小改动范围

| 模块 | 改动程度 | 职责与最小改动摘要 |
|---|---|---|
| [fuzzy.rs](../../xime-rs/crates/xime-core/src/fuzzy.rs) | 小（+70 行） | 音节下标查找、QWERTY 邻键判定、合法性校验、带元数据的变体枚举接口 |
| [engine.rs](../../xime-rs/crates/xime-core/src/engine.rs) | 中（+90 行） | `TypoTag` 随边/路径传播、解码期查抑制与动态罚分、`Engine` 暴露 `origins` 且严守 `<= 128B` |
| [learning.rs](../../xime-rs/crates/xime-core/src/learning.rs) | 中（+260 行） | `TypoState`、`Y/N/S/X/W/Z` 解析/快照/淘汰、双向惩罚公式、合并落盘、`rerank_with_origins` |
| [session.rs](../../xime-rs/crates/xime-core/src/session.rs) | 小（+45 行） | 新增 `pick_engine` 与 `raw_commit_engine`，统一收口中文上屏与原样提交 |
| [fcitx_dbus.rs](../../xime-rs/src/fcitx_dbus.rs) | 极小（~5 行） | `select_candidate` 中文分支从 `pick_for` 切到 `pick_engine` |
| [dict.rs](../../xime-rs/crates/xime-core/src/dict.rs) | **零改动** | 静态词库与用户词表保持纯粹，不受错拼学习侵入 |

### 4.1 `fuzzy.rs` 接入细节
1. 基于已有有序 `SYLLABLES`（409 条 `< u16::MAX`）暴露：
   ```rust
   pub fn syllable_index(s: &str) -> Option<u16>
   pub fn syllable_str(idx: u16) -> &'static str
   ```
2. 新增 `TypoKind` 与 `TypoTag`（8 字节、`Copy`）：
   ```rust
   #[derive(Clone, Copy, Debug, PartialEq, Eq)]
   pub struct TypoTag {
       pub typed_start: u8,   // 相对整串 Engine::input 的起始字节偏移
       pub typed_end: u8,     // 相对整串 Engine::input 的结束字节偏移
       pub intended_idx: u16, // SYLLABLES 下标，零堆分配
       pub kind: TypoKind,
   }
   ```
3. 新增 QWERTY 邻键表 `keys_adjacent(a: u8, b: u8) -> bool`（26 项静态常量），在 `for_each_fix` 替换分支区分 `TypoKind::Neighbor` 与 `TypoKind::Substitute`；同时提供 `is_valid_typo_pair(kind, typed, intended) -> bool` 供 `learning.rs` 写入/回放校验。
4. 新增 `for_each_variant_with_meta`、`for_each_repair_with_meta`、`for_each_tail_repair_with_meta`，回调 `FnMut(&str, usize, usize, u16, TypoKind)`（修复串、相对 `sub` 的 `start..end`、`intended_idx`、`kind`）。保留原有三个公开函数作为薄包装，**不破坏任何现有单测**。

### 4.2 `engine.rs` 接入细节
1. **`Engine` 结构体大小控制**：
   - `Engine` 新增私有字段 `origins: Option<Box<Vec<Option<TypoTag>>>>`（仅 **8 字节**！`size_of::<Engine>()` 从 `104B` 变为 `112B`，远低于 [engine.rs:869](../../xime-rs/crates/xime-core/src/engine.rs#L869) 的 `<= 128B` 红线，且 `Engine::new()` 保持 `None` 零分配！）。
   - 提供只读方法：
     - `pub fn origin(&self, idx: usize) -> Option<TypoTag>`
     - `pub fn has_typo_candidate(&self) -> bool`
     - `pub fn repaired_key(&self, idx: usize) -> Cow<'_, str>`（将 `self.input[start..end]` 替换为 `syllable_str(intended_idx)`）
2. **网格边与路径透传**：
   - `Edge` 新增 `typo: Option<TypoTag>`。
   - `Decoder::paths` 元素扩展为 `(f32, String, u32, u32, Option<TypoTag>)`（或命名 `struct PathEntry`）；路径拼接时保留 `ptypo.or(e.typo)`；因近似边 `to == len`，路径上最多出现一次，不破坏 `(text, val_id, second)` 去重（若同一文本同时存在字面路径与近似路径，字面路径代价更低天然胜出）。
   - `Decoder::decode` 头部检查一次 `let suppressed = learning::is_typo_suppressed(input);`；在 `collect_edges` 的近似匹配分支（[engine.rs:260](../../xime-rs/crates/xime-core/src/engine.rs#L260)）：
     - 若 `suppressed` 为真，直接跳过整个近似匹配块；
     - 否则调用 `learning::with_typo_reader(|reader| { ... })`（整次近似枚举只持一次 `RwLock` 读锁；若 `HAS_TYPO_STATE == false` 则零锁返回默认常量）：
       - 对每个变体调用 `reader.penalty(kind, typed, intended, !single)`，返回 `None` 则跳过，返回 `Some(pen)` 则以 `cost: word_cost(h.freq) + pen` 与 `typo: Some(TypoTag { typed_start: (i + local_start) as u8, typed_end: (i + local_end) as u8, intended_idx, kind })` 入边。
3. **重排与 emoji 对齐**：
   - [engine.rs:412](../../xime-rs/crates/xime-core/src/engine.rs#L412) 改为调用 `learning::rerank_with_origins(&self.input, &mut self.cands, &mut self.cost, &mut origins)`；
   - [engine.rs:424-427](../../xime-rs/crates/xime-core/src/engine.rs#L424-L427) 插入 emoji 时同步在 `origins` 对应位置 `insert(slot, None)`。

### 4.3 `session.rs` 与前端接入细节
1. 保留 `pub fn pick_for(key: &str, idx: usize, cands: &[String]) -> Option<String>` 签名与语义不变（供英文引擎与已有单测/评估脚本向后兼容）。
2. 新增两个收口函数：
   ```rust
   /// 中文引擎统一选词入口：合并记录 P + (可选 Y 或 N)
   pub fn pick_engine(engine: &Engine, idx: usize) -> Option<String>

   /// 原样提交输入串（Wayland enter_raw 回车）：存在纠错候选时写 S 抑制
   pub fn raw_commit_engine(engine: &Engine) -> String
   ```
3. 将 [session.rs](../../xime-rs/crates/xime-core/src/session.rs) 中全部 6 处中文 `pick_for(&st.engine.input, ..., &st.engine.cands)`（`KS_SPACE`、`KS_RETURN(!enter_raw)`、`0x31..=0x39`、标点顶字、`commit_current`、`commit_upper_with`）以及 [fcitx_dbus.rs:443](../../xime-rs/src/fcitx_dbus.rs#L443) 替换为 `pick_engine(&st.engine, ...)`；将 [session.rs:647](../../xime-rs/crates/xime-core/src/session.rs#L647) `enter_raw` 分支改为 `raw_commit_engine(&st.engine)`。

### 4.4 `dict.rs` 为何零改动
`dict.rs` 只负责只读静态词表与用户词表查找；所有近似变体在 `engine.rs` 中拼好目标串后直接调用现有 `dict::exact_into`，且错拼学习绝不注入 `user_words`，因此 `dict.rs` 无需任何修改。

---

## 5. 隐私、长度 / 频率限制、性能与并发

### 5.1 隐私保护
- **密码框零采集**：[session.rs:1033](../../xime-rs/crates/xime-core/src/session.rs#L1033) 在 `st.sensitive == true` 时已全键透传，绝不进入 `Engine` 与 `pick_engine`/`raw_commit_engine`。
- **数据最小化**：`Y`/`N`/`W` 仅记录单音节级 2–6 字节小写 ASCII 映射，不含整句上下文、不含汉字、不含应用名；`S`/`Z` 仅记录触发过纠错且被用户显式原样提交的纯字母串。
- **用户可控与可清除**：支持 `XIME_LEARNING=off` / `XIME_TYPO_LEARNING=off` 关闭；`--clear-history` 全清，Phase 2 新增 `--clear-typos`（仅清错拼与抑制，保留选词与用户词）和 `--unsuppress-typo <INPUT>`。新建 `learning.tsv` 时显式收紧权限至 `0o600`。

### 5.2 长度、字符与容量限制
| 项目 | 约束 | 理由 |
|---|---|---|
| `Y/N/W` 的 `typed` | `Fuzzy`: `2..=6`；`Repair`: `3..=6`；纯 `[a-z]` | 保护双字母简拼，防非拼音脏数据 |
| `Y/N/W` 的 `intended` | 必须命中 `fuzzy::SYLLABLES`，且 `typed != intended` | 严格限制在 409 个合法音节集合内 |
| `S/X/Z` 的 `input` | `2..=32`（`MAX_INPUT`），纯 `[a-z]` | 对齐引擎输入上限，过滤含符号/空格串 |
| 单项计数 | `accepted` / `rejected` / `commits` 饱和封顶 `1000` | 防整数溢出与单条无限权重 |
| 表容量上限 | `pairs <= 1024`、`suppressed <= 1024` | 内存上限 < 120 KB，文件快照可控 |

### 5.3 性能与热路径预算
- **零历史快路径**：`HAS_TYPO_STATE.load(Ordering::Relaxed) == false` 时，解码过程不触碰 `RwLock`、不查哈希表，与现有性能完全一致。
- **有历史解码路径**：单次 `decode` 至多 1 次 `is_typo_suppressed` + 1 次 `with_typo_reader` 读锁；双层 `HashMap` 借用 `&str` 查询**零堆分配**；`TypoTag` 为 8 字节 `Copy`，不增加路径克隆分配。
- **写入合并（关键优化）**：新增 `learning::record_pick_with_typo(pick_key, text, typo_event)`，当选词同时触发 `P` 与 `Y`（或 `P` 与 `N`）时，在**同一把内存写锁与同一把 `flock` 内拼成一个 `P\t...\nY\t...\n` 载荷单次 `write_all` 落盘**，磁盘同步次数与现有实现完全持平（不翻倍）。

### 5.4 多进程并发
- Wayland / fcitx5 DBus / IBus 三前端共用 `learning.lock` 的 `flock(LOCK_EX)` + `O_APPEND` 写盘，单次合并写保证 `P` 与 `Y/N` 原子落盘不交错。
- 压缩时沿用 [learning.rs:602](../../xime-rs/crates/xime-core/src/learning.rs#L602) 先重放磁盘再原子 `rename` 替换，天然吸收其他前端写入的 `Y/N/S/X`。
- Phase 2 可选增加与 [session.rs:436](../../xime-rs/crates/xime-core/src/session.rs#L436) 同款的 500ms 节流 `(mtime, len)` 增量刷新，使多前端进程在不重启的情况下也能互相看到最新的错拼/抑制记录。

---

## 6. 测试矩阵、`eval_learning` 评估指标与通过阈值

### 6.1 单元测试（保障现有 229 项零退化 + 新增约 25 项）
- **`fuzzy.rs`**：
  - `syllable_index` / `syllable_str` 覆盖全部 409 个音节往返一致；
  - `for_each_*_with_meta` 对 `sijian→shijian`、`nihap→nihao`、`sahng→shang`、`shabg→shang` 的 `typed`/`intended`/`kind` 断言；
  - `is_valid_typo_pair` 拒绝对非法映射（相等、非音节目标、超长、编辑距离 > 1、双字母 `Repair`）。
- **`learning.rs`**：
  - 正向折扣随 `accepted` 单调递减且受硬下限 `FUZZY_FLOOR = 1.0` / `REPAIR_FLOOR = 2.6` 约束；
  - 拒绝权重 `2.0` 抵消折扣、加罚单调递增、达到屏蔽阈值返回 `None`；
  - 30 天半衰期与 90 天单次抑制 TTL 的确定性时钟校验（复用 `eval_set_now`）；
  - `Y/N/S/X/W/Z` 解析、回放、`snapshot_lines` 往返幂等，及旧 `v1` 日志兼容；
  - 1024 上限淘汰保留刚写入新项；
  - `rerank_with_origins` 校验：字面首选即使在低频下也不会被高频 `picks` 的错拼候选反超。
- **`engine.rs`**：
  - 保持 `size_of::<Engine>() <= 128` 且 `Engine::new()` 零分配；
  - 单音节护栏：`si → shi` 接受 100 次后，输入 `si` 首选仍为「四」；
  - 简拼护栏：`nh → 你好`、`zg → 这个` 不受错拼记录影响；
  - 抑制生效：`S shabg` 后 `shabg` 不再产生修复候选，未抑制的 `nihap` 仍可修复。
- **`session.rs`**：
  - 选中纠错候选同时写 `P(规范拼音)` + `Y`，不把错拼串写进 `P`/`Q`；
  - 首位纠错时选第 2 位字面候选写 `P` + `N`；
  - `enter_raw = true` 回车原样上屏：有纠错候选写 `S`，无纠错候选不写 `S`；
  - `Esc` / `toggle_keep_leftover` 不写 `Y/N/S`。

### 6.2 端到端集成测试（扩展 [learning_e2e.rs](../../xime-rs/crates/xime-core/tests/learning_e2e.rs)）
复用独立子进程 + 临时 `XDG_STATE_HOME` 夹具，新增 5 个子进程场景：
1. **错拼学习重启持久化**：选纠错词 → 子进程重启重放 → 验证折扣生效且 `P` 键为规范拼音；
2. **拒绝与抑制闭环**：`enter_raw` 原样上屏 `shabg` → 重启后同串不再出纠错候选；
3. **压缩快照折叠**：混合 2 万条 `P`/`Y`/`N`/`S` 触发压缩 → 文件只保留 `A`/`B`/`T`/`Q`/`W`/`Z` 聚合行，重放后的选词、错拼对与抑制统计与压缩前一致，且不再出现逐条 `Y`/`N`/`S` 行。
4. **多进程并发合并写**：8 个子进程并发执行 `pick_engine`（混合触发 `P+Y`、`P+N`）与 `raw_commit_engine`（触发 `S`），各写 50 次；验证 `flock(LOCK_EX)` + 单载荷 `write_all` 下无半行/截断/交错，重放后的 `picks`、`pairs`、`suppressed` 总计数精确守恒；
5. **开关与隐私隔离**：
   - `XIME_TYPO_LEARNING=off`：正常记录 `P`，不写 `Y/N/S`，且解码期跳过错拼折扣与抑制（回退纯静态 `FUZZY_PENALTY = 2.0` / `REPAIR_PENALTY = 4.0`）；
   - `XIME_LEARNING=off`：既不写 `P` 也不写 `Y/N/S`，但已有日志中的 `W/Z` 仍可只读生效（除非同时设 `XIME_TYPO_LEARNING=off`）；
   - `ctx.sensitive = true`（密码框）：输入错拼串并按空格或回车，既不建文件也不增行，退出密码框后的对照组正常记录。

---

### 6.3 `eval_learning` 评估扩展与通过阈值

基于现有 [eval_learning.rs](../../xime-rs/crates/xime-core/examples/eval_learning.rs) 的隔离临时目录 + `eval_set_now` 确定性时钟机制，以**完全向后兼容现有 `static` / `online` 参数与 TSV 语料格式**为前提做最小扩展：

#### (1) `eval_learning` 最小改造点
- **选词接入**：`online` 模式中由 `session::pick_for(pinyin, idx, &cands)` 改为在 `Engine` 上执行 `session::pick_engine(&engine, idx)`（同步触发 `P` + 可选 `Y`/`N`）。
- **可选第 4 列动作字段（仅 `online` 流）**：保持 3 列 `dt<TAB>pinyin<TAB>target` 语义不变（默认为 `pick`）；当第 4 列存在时支持：
  - `pick`：查找 `target` 并通过 `pick_engine` 选词上屏；
  - `raw`：忽略 `target`，调用 `session::raw_commit_engine(&engine)` 模拟原样上屏拉丁串（验证 `S` 抑制闭环）；
  - `check`：仅查询并统计当前排名/是否产出纠错候选，不写日志（用于测衰减后探针）。
- **新增指标输出**：
  - `static` 模式新增打印：`typos` / `suppressed` 加载条数、`typo_top1_gained`、`literal_top1_damaged`（字面正常查询 Top-1 受损计数）、以及 `decode_p50/p95` 差值百分比；
  - `online` 模式将事件自动按「是否命中错拼/模糊音」拆分为 `clean`（正常输入）、`typo_first`（首次错拼）、`typo_repeat`（重复错拼）与 `suppressed_probe`（抑制后复查）四行输出。

#### (2) 建议的四类评测数据集（存放于本地评估脚本/fixture，不增大核心二进制）
1. **干净回归集（Clean Guard，>= 200 条）**：覆盖 [engine.rs](../../xime-rs/crates/xime-core/src/engine.rs) 全部常用词、长句、三元消歧、现代/领域词、单音节（`si`/`shi`/`yi`/`ni`）、双字母简拼（`nh`/`zg`/`zm`），在**灌入高强度错拼日志（满载 1024 条）**后执行 `static` 对比；
2. **个人错拼重复流（Typo Online Stream，>= 120 事件）**：混合方言模糊音（`sijian`、`zongguo`、`lanfang`、`cengjing`）与编辑距离 1 尾错（`nihap`、`shabg`、`sahng`），每条重复 3–5 次，间隔 5s–7d；
3. **拒绝与抑制流（Reject & Suppress Stream，>= 40 事件）**：包含「误纠占首位时手选第 2 位字面词」序列及「`raw` 原样提交 `wifi`/`shabg`/`sudo` 后复查 + 90 天衰减复查」序列；
4. **满载性能压测日志**：构造 1024 条 `W` + 1024 条 `Z` + 5000 条 `A` 的满载快照，测 `eval_reload` 重放耗时与解码延迟。

#### (3) 量化通过阈值（合并门禁）

| 评估维度 | 指标 | 通过阈值 |
|---|---|---|
| **回归零退化** | `cargo test --workspace` | 现有 **229 项** 100% 通过 + 新增单元/E2E 测试全绿 |
| **干净输入防劫持** | 满载错拼日志下，干净回归集 `literal_top1_damaged` | **严格 = 0**（含单音节、双字母简拼、上下文消歧全部 0 受损） |
| **错拼正向收益** | `online` 模式下 `typo_repeat` 相对 `typo_first` 的 Top-1 提升（或 MRR 提升） | Top-1 **>= +5.0pp** 且 MRR **>= +0.05**，无退化样例 |
| **拒绝纠偏能力** | 连续拒绝首位误纠 3 次后（无接受历史） | 第 4 次同输入该错拼变体 **100% 退出候选** |
| **原样抑制精准度** | `raw` 提交后同串再输入不产生纠错候选；未抑制邻近串不受影响 | 目标串抑制率 **100%**，非目标串误抑率 **0%**；单次抑制 90 天后自动恢复 |
| **空历史性能开销** | 空 `learning.tsv` 下 `decode_p95` 相对改动前基线 | 增幅 **<= +3%**（零锁快路径生效） |
| **满载性能与重放** | 满载（1024 `W` + 1024 `Z` + 5000 `A`）下 `decode_p95` 增量 / `replay` 耗时 | `decode_p95` 增量 **<= +0.15ms**；`replay` **< 5ms**；`pick_ms` P95 **< 0.5ms** |
| **内存体积红线** | `std::mem::size_of::<Engine>()` 与 `Engine::new()` 初始堆分配 | `<= 128` 字节（预期 `112` 字节）；初始容量均为 `0` |

---

## 7. 分阶段实施与开关 / 回滚策略

按「先观测埋点 → 再读盘记账 → 再调价生效 → 最后 CLI 与增强项」的顺序拆为 4 个独立可合入阶段，任何阶段出问题均可单独回退。

### 7.1 分阶段实施路线

#### Phase 0：元数据穿透（零行为变化）
- **改动文件**：[fuzzy.rs](../../xime-rs/crates/xime-core/src/fuzzy.rs)、[engine.rs](../../xime-rs/crates/xime-core/src/engine.rs)
- **内容**：
  - `fuzzy.rs` 增加 `syllable_index`/`syllable_str`、`TypoKind`/`TypoTag`、QWERTY 邻键表、`is_valid_typo_pair`、`for_each_*_with_meta`；
  - `engine.rs` 在 `Edge`/`PathEntry`/`Engine` 中传播 `Option<TypoTag>`，对外暴露 `origin()`、`has_typo_candidate()`、`repaired_key()`；不改动任何罚分数值与重排逻辑。
- **退出门槛**：229 项旧测试 + `fuzzy.rs`/`engine.rs` 新增元数据单测全通过；`size_of::<Engine>() <= 128`；解码输出与基线逐字节一致。

#### Phase 1：日志扩展与影子采集（Shadow Mode）
- **改动文件**：[learning.rs](../../xime-rs/crates/xime-core/src/learning.rs)、[session.rs](../../xime-rs/crates/xime-core/src/session.rs)、[fcitx_dbus.rs](../../xime-rs/src/fcitx_dbus.rs)
- **内容**：
  - `learning.rs` 实现 `TypoState`、`Y/N/S/X/W/Z` 解析/回放/快照压缩/1024 上限淘汰、`record_pick_with_typo` 与 `record_typo_suppress`；
  - `session.rs` 与 `fcitx_dbus.rs` 接入 `pick_engine` / `raw_commit_engine`，落盘规范化 `P` 键与 `Y/N/S`；
  - 此阶段可先在 `XIME_TYPO_LEARNING=shadow` 下验证真实日志质量（只记账、不调价），确认无垃圾写入。
- **退出门槛**：`learning.rs`/`session.rs` 单测 + `learning_e2e.rs` 新增 5 场景全通过；日志往返压缩幂等；`dict.rs` 零改动。

#### Phase 2：解码期动态调价、抑制生效与防劫持护栏
- **改动文件**：[learning.rs](../../xime-rs/crates/xime-core/src/learning.rs)、[engine.rs](../../xime-rs/crates/xime-core/src/engine.rs)、[eval_learning.rs](../../xime-rs/crates/xime-core/examples/eval_learning.rs)、[main.rs](../../xime-rs/src/main.rs)、[cli.rs](../../xime-rs/src/cli.rs)
- **内容**：
  - `learning.rs` 实现 `is_typo_suppressed`、`with_typo_reader`（含 30 天衰减、双向调价、硬下限与局部屏蔽）、`rerank_with_origins` 字面首选保护护栏；
  - `engine.rs` 接入抑制跳过、动态罚分与单音节免折护栏；
  - `main.rs`/`cli.rs` 在 `--history` 摘要中补充错拼/抑制条数，新增 `--clear-typos` 与 `--unsuppress-typo <INPUT>`；
  - `eval_learning.rs` 补全错拼评估输出并跑通 §6.3 全部门禁阈值。
- **退出门槛**：§6.3 所有量化指标达到通过阈值；三前端（Wayland / fcitx5 DBus / IBus）手测正常。

#### Phase 3：可选增强（按真实数据决定是否启用）
- 多前端 500ms 节流 `(mtime, len)` 增量刷新（跨进程无需重启感知最新错拼/抑制）；
- 审慎评估「回删改写（Backspace-Retype）」隐式纠错，仅当真实语料证明显式反馈覆盖不足时，以独立环境变量门控实验。

---

### 7.2 运行期开关与优先级矩阵

新增独立环境变量 `XIME_TYPO_LEARNING`（采用 `OnceLock` 读取，测试/评估器可经 `#[doc(hidden)] eval_set_typo_mode(...)` 覆盖），支持三个取值，默认 `on`（Phase 1 灰度期可临时设 `shadow`）：

| `XIME_LEARNING` | `XIME_TYPO_LEARNING` | 自动写 `P` | 自动写 `Y/N/S` | 解码期错拼折扣与抑制生效 | 说明 |
|---|---|---|---|---|---|
| `on`（默认） | `on`（默认） | 是 | 是 | **是** | 完整开启错拼学习 |
| `on` | `shadow` | 是 | 是 | 否（退回静态 `2.0`/`4.0`） | 影子模式：只收集日志与规范化 `P`，不影响任何排序 |
| `on` | `off` / `0` / `false` | 是 | 否 | 否 | 仅关闭错拼学习，保留选词历史与个人 n-gram |
| `off` / `0` / `false` | `on` / `shadow` | 否 | 否 | 是（仅只读已有日志） | 与现有 `XIME_LEARNING=off` 语义完全对齐 |
| `off` | `off` | 否 | 否 | 否 | 彻底关闭全部学习与错拼调价 |

> 手动 CLI 操作（`--add-word`、`--del-word`、`--unsuppress-typo`、`--clear-typos`、`--clear-history`）不受 `XIME_LEARNING=off` / `XIME_TYPO_LEARNING=off` 阻塞。

---

### 7.3 回滚策略

1. **运行期秒级止血（零重启/免发版）**：
   - 发现线上误纠或排序异常，立即设置 `XIME_TYPO_LEARNING=off` 重启输入法进程，即可 100% 回退到静态 `FUZZY_PENALTY = 2.0` / `REPAIR_PENALTY = 4.0` 与原始 `rerank`，不丢失用户已有 `P/U/A/B/T/Q` 数据；
   - 若仅需撤销个别错误抑制或清空错拼数据，执行 `xime --unsuppress-typo <INPUT>` 或 `xime --clear-typos`（原地追加墓碑或重写快照保留 `A/B/T/Q/U`）。
2. **代码级分阶段回滚**：
   - Phase 2 回滚：仅 revert `engine.rs` 中动态罚分/抑制接线与 `rerank_with_origins` 切换，立刻退回 Phase 1 影子态；
   - 全量版本降级：因沿用 `# xime-learning v1` 且旧版 `learning.rs:382` 对未知行静默忽略（`_ => {}`），直接回退二进制即可正常启动并保留全部选词/用户词数据（唯一副作用已在 §2.3 注明：旧版触发压缩时会丢弃 `Y/N/S/X/W/Z` 行）。

