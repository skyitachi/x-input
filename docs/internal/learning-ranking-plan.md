# xime 选词学习提频与用户词优先级修复执行计划

> 设计产出：Antigravity（2026-12-19）
> 执行方：CodeBuddy（通过 Orca Orchestration 调度）
> 目标范围：`xime-rs/crates/xime-core/src/{dict.rs,learning.rs,engine.rs}`、`xime-rs/src/{fcitx_dbus.rs,wayland.rs}`、对应单元测试与 `tests/learning_e2e.rs`

---

## 0. 问题背景与根因摘要

实测用户真实日志 `~/.local/state/xime/learning.tsv` 与 `dict.bin` 后，确认「高频选词（如 `benji -> 本机` 选 7 次、`chufa -> 触发` 选 2 次、`feishu -> 飞书` 选 2 次、`jiqi -> 机器` 选 4 次）长期无法进入第一候选」由以下 4 个问题共同导致：

1. **`dict.rs` 真实 Bug（已有内置词的用户词被静默丢弃）**：
   - `dict::exact_into` / `dict::prefix_into` 先扫描静态 `dict.bin`，再扫描 `dict.txt` 与 `learning::user_words_*`。
   - `push_hit`（`dict.rs:202`）遇到 `out.iter().any(|x| x.val == h.val)` 直接 `return`，**不比较 `freq`**。
   - 结果：任何已存在于内置词库该键前 6 名的词（如 `benji -> 本机`），即使通过 `xime --add-word benji 本机`（权重 `1_000_000`）或 `dict.txt` 添加，也会被静默丢弃、完全不生效。
2. **`learning.rs` 选词提频被 `MAX_BOOST = 0.35` 封顶且忽略 `key`**：
   - 词频差 1 个数量级 = `1.0` 代价，`0.35` 最多只抵消 2.24 倍静态词频差，而 `本级(80959)` 与 `本机(893)` 差 91 倍（代价差 `1.96`），`出发(67224)` 与 `触发(4233)` 差 16 倍（代价差 `1.20`）。
   - 单纯调大对数空间的 `MAX_BOOST` 依然无法解决「用户曾误选过旧首位（如 `本级` 4 次）后连续选新词（`本机` 7 次）」的场景：凹函数对数差远小于静态鸿沟。
   - `rerank_with_origins(_key, ...)` 完全忽略 `_key`，且只在整句解码后重排，无法作用于长句解码词图（如 `benjidizhi -> 本机地址`）。
3. **盲打误上屏 → 立即回删重选反向污染**：
   - 真实日志中多次出现短时间同键改选（如 `17:28:31 benji 本级` → 4 秒后 `17:28:35 benji 本机`；`laqu 拉去` → 2 秒后 `laqu 拉取`）。
   - 当前逻辑既把误上屏词计为有效选词，又因间隔 `≤ 10s` 错建了 `本级 -> 本机`、`拉去 -> 拉取` 脏 bigram。
4. **CLI 写入用户词后后台守护进程不感知**：
   - `xime --add-word` / `--del-word` / `--clear-history` 改写磁盘 `learning.tsv` 后，常驻 `xime --both` 仅在启动时调过一次 `learning::init()`，不重启不生效。

---

## 1. 设计约束（必须严格遵守）

- **零新增外部依赖**，保持纯 Rust 与现有 `learning.tsv` 纯文本追加日志架构。
- **日志格式向后兼容**：继续使用 `# xime-learning v1` 文件头，新增压缩快照行类型 `K` 可被旧版 `_ => {}` 安全忽略；老日志无需手动迁移即可自动受益。
- **既有护栏零退化**：
  - `size_of::<Engine>() <= 128` 且 `Engine::new()` 零堆分配断言必须保持通过；
  - 错拼/模糊音候选**禁止**吃按-key 学习提频，字面首选保护护栏（`rerank_origins_protects_literal_top`）保持不变；
  - 弱候选防复活（`rerank_does_not_resurrect_weak_candidates`）、密码框不记录（`sensitive=true`）、`XIME_LEARNING=off` 均保持通过；
  - 现有 `cargo test --workspace` 全部测试必须通过。
- **不改构建期二进制数据文件**（本轮不重写 `dict.bin` / `ngram.bin` / `atlas.bin`，聚焦运行时引擎与学习机制根治）。

---

## 2. 分阶段实施任务清单

### Task 1：修复 `dict.rs` `push_hit` 吞掉用户词高权重的 Bug

**修改文件**：`xime-rs/crates/xime-core/src/dict.rs`

1. 修改 `fn push_hit(out: &mut Vec<Hit>, cap: usize, h: Hit)`：
   - 当 `out` 中已存在同形词条 `idx`（`out[idx].val == h.val`）时：
     - 若 `h.freq <= out[idx].freq`，保持现状直接 `return`；
     - 若 `h.freq > out[idx].freq`，更新 `out[idx].freq = h.freq`；若 `out[idx].val_id == u32::MAX && h.val_id != u32::MAX` 才更新 `val_id`（即**优先保留内置词的有效 `val_id`**，确保三元语言模型上下文不丢失）；随后将 `out[idx]` 向前冒泡维持降序并返回。
2. 拆分精确查表接口，隔离字面匹配与模糊/错拼匹配：
   - 保留现有 `pub fn exact_into(p: &str, cap: usize, variant: Variant, out: &mut Vec<Hit>)`（默认开启按-key 选词动态提频）；
   - 新增 `pub fn exact_into_static(p: &str, cap: usize, variant: Variant, out: &mut Vec<Hit>)`（供模糊音与错拼修复边调用：包含静态词库 + 手动用户词，但**不叠加**按-key 自动学习提频，防止模糊音/错拼借学习词频抢占字面首选）。
   - 在 `exact_into`（字面路径）完成静态词扫描后、叠加手动用户词前（或之后，但保证手动用户词 `USER_FREQ` 仍占优），调用 `learning::apply_key_pick_boosts(p, out)` 更新匹配词条的 `freq` 并维持降序。
   - 注意：静态 `dict.bin` 同一键最多 `MAX_SAME_KEY = 6` 个词，单音节 `cap = 26`，因此对 `out` 原地加频并重排即可覆盖全部候选，不会改变 `val_id`。
3. 同步修改 `xime-rs/crates/xime-core/src/engine.rs`：
   - 第 246 行字面精确匹配继续调用 `dict::exact_into(...)`；
   - 第 324 行模糊音/错拼修复回调内改为调用 `dict::exact_into_static(...)`。

**验收要点**：
- `dict::tests` 新增单测：对已存在于内置词库前 6 名的词（如 `benji -> 本机`），通过用户词（`U` 事件或 `push_hit` 高频升级）能够跃升到首位，且 `val_id != u32::MAX` 被保留。

---

### Task 2：`learning.rs` 引入按 `(key, text)` 线性动态词频 + 同键短间隔改选去噪 + `K` 快照

**修改文件**：`xime-rs/crates/xime-core/src/learning.rs`

1. **新增常量（标定于 `dict.bin` 词频分布 `p95=6.5k / p99=35.6k / p99.5=67.9k / USER_FREQ=1M`）**：
   - `KEY_PICK_FREQ_PER_EFF: f32 = 50_000.0`（每次有效按-key 选词等价叠加 50,000 动态词频）
   - `KEY_PICK_FREQ_CAP: u32 = 500_000`（按-key 自动学习封顶 500,000，严格低于手动用户词 `DEFAULT_USER_WEIGHT = 1_000_000`，且不撼动百万级超高频词如 `我们`/`中国`）
   - `KEY_PICK_HALF_LIFE_SECS: f64 = 14.0 * 24.0 * 60.0 * 60.0`（14 天半衰期）
   - `MAX_KEY_PICK_KEYS: usize = 4096`（防内存无界增长的容量上限，淘汰最久未用的键）
   - `RETYPE_CORRECTION_SECS: u64 = 15`（同键短间隔改选判定窗口）
   - `HAS_KEY_PICKS: AtomicBool = AtomicBool::new(false)`（热路径零锁快路径标志，无按-key 记录时不拿读锁）

2. **扩展内存态 `State` 与 `PickCtx`**：
   - `State` 新增 `key_picks: HashMap<String, HashMap<String, PickStat>>`（`key -> text -> PickStat`）。
   - `PickCtx` 新增两个回滚字段：
     - `prev_pick_last: u64`（本次选词前 `picks[text].last`，新增词条为 0）
     - `prev_key_last: u64`（本次选词前 `key_picks[key][text].last`，新增词条为 0）

3. **同键短间隔改选去噪（`State::apply_pick`）**：
   - 判定条件：`!key.is_empty()` 且 `self.last` 存在且 `prev.key == key` 且 `prev.text != text` 且 `ts.saturating_sub(prev.ts) <= RETYPE_CORRECTION_SECS`。
   - 命中改选时：
     1. 回滚 `picks[prev.text]`：`count = count.saturating_sub(1)`；若归零则删除该键，否则恢复 `last = prev.prev_pick_last`；
     2. 回滚 `key_picks[prev.key][prev.text]`：同理 `count = count.saturating_sub(1)`；归零则删除（空内层 map 一并清理），否则恢复 `last = prev.prev_key_last`；
     3. **跳过** `add_bigram(&prev.text, &text)`、`add_trigram(...)` 与 `pairs` 记录；置 `self.earlier = None`，避免错误词串污染个人上下文。
   - 正常记录当前 `(key, text)`：
     - 更新 `picks[text]`（先记录 `prev_pick_last`）；
     - 若 `!key.is_empty()`，更新 `key_picks[key][text]`（先记录 `prev_key_last`，超容量时淘汰最旧键）。

4. **日志快照与回放兼容（`K` 行）**：
   - `snapshot_lines` 新增输出：`K\t{last}\t{count}\t{key}\t{text}\n`（按 `key`、`text` 排序保证快照确定性）。
   - `apply_line` 新增解析分支 `"K" if parts.len() >= 5`：校验 `user_key_ok(key)` 与文本长度后写入 `key_picks`（累加 `count`、`last.max`）。
   - 在 `init()`、`eval_reload()`、`record_pick_with_typo()`、`clear()` 等状态变更点同步刷新 `HAS_KEY_PICKS`。

5. **按-key 动态词频查询接口与防重复计分**：
   - 新增 `pub fn key_pick_freq_bonus(key: &str, text: &str) -> u32` 及批量无额外锁开销的 `pub fn with_key_picks<R>(key: &str, f: impl FnOnce(&HashMap<String, u32>) -> R)` 或直接提供 `pub fn apply_key_pick_boosts(key: &str, hits: &mut [crate::dict::Hit])`（优先使用 `HAS_KEY_PICKS` 零锁快路径；单次读锁完成 `key_picks.get(key)` 查找，仅当命中时原地给 `hit.freq` 加上 `key_pick_bonus(stat, now)` 并按 `freq` 降序重排，保持 `val_id` 不变）。
   - 公式：
     ```rust
     fn key_pick_bonus(count: u32, last: u64, now: u64) -> u32 {
         if count == 0 {
             return 0;
         }
         let decay = if last == 0 {
             1.0
         } else {
             let age = now.saturating_sub(last);
             0.5_f64.powf(age as f64 / KEY_PICK_HALF_LIFE_SECS) as f32
         };
         let eff = count as f32 * decay;
         if eff < 0.05 {
             return 0;
         }
         let raw = (eff * KEY_PICK_FREQ_PER_EFF).round();
         (raw as u32).min(KEY_PICK_FREQ_CAP)
     }
     ```
   - **防重复计分**：在 `rerank_with_origins(key, cands, cost, origins)` 中真正传入 `key` 到 `rerank_with_origins_inner`：
     - 若 `!key.is_empty()` 且 `state.key_picks.get(key).is_some_and(|m| m.contains_key(c.as_str()))`，说明该候选已在 `dict::exact_into` 词图阶段拿过按-key 线性词频加成，此处不再叠加全局 `picks[c]` 减免，只保留个人 bigram/trigram 上下文加成（受 `PERSONAL_MAX_BOOST` 约束）。
     - `rerank_with`（单测入口）传 `key = ""`，确保既有重排单测行为完全不变。

---

### Task 3：`learning.tsv` 节流热重载（CLI 加删词无需重启守护进程）

**修改文件**：`xime-rs/crates/xime-core/src/learning.rs`、`xime-rs/src/fcitx_dbus.rs`、`xime-rs/src/wayland.rs`

1. 在 `learning.rs` 增加文件指纹缓存（`mtime` + `len`，保存在 `Mutex<Option<FileStamp>>`）与节流时间戳（`AtomicU64`，间隔 `1000ms`）：
   - `load_from_disk_locked()` 与 `append_payload_and_maybe_compact()` 成功读写后更新 `FileStamp`，使守护进程**自身的写入不会触发自重载**。
   - 新增 `pub fn maybe_reload() -> bool`：
     - 若 `NOW_OVERRIDE != 0`（测试固定时钟）或 `STORE.get().is_none()`，直接返回 `false`；
     - 距上次检查不足 1 秒直接返回 `false`；
     - `fs::metadata(&path)` 对比 `(mtime, len)`，一致返回 `false`；
     - 发生变化（外部 CLI 执行了 `--add-word`/`--del-word`/`--clear-history`/`--clear-typos`）则在 `with_lock` 下重新 `load_from_disk_locked()` 替换内存 `STORE`，并刷新 `HAS_TYPO_STATE` 与 `HAS_KEY_PICKS`，返回 `true`。
2. 在 `fcitx_dbus.rs` 和 `wayland.rs` 现有 `self.config.maybe_reload()` 旁顺带调用 `xime_core::learning::maybe_reload()`（只检查按键/状态入口，零热路径阻塞）。

---

### Task 4：补充测试与全量验证

1. **新增单元测试**：
   - `dict.rs`：
     - `user_word_overrides_existing_builtin_hit_and_keeps_val_id`（用户词覆盖内置词库已存在词条的 `freq` 且保留 `val_id`）；
   - `learning.rs`：
     - `key_pick_bonus_grows_decays_and_caps`（单次、多次、14 天半衰期衰减、500k 封顶）；
     - `retype_correction_rolls_back_wrong_pick_and_skips_dirty_bigram`（15s 内同键改选回滚前词计数与时间戳、不建脏 bigram；超过 15s 不回滚）；
     - `snapshot_roundtrip_preserves_key_picks`（`K` 行压缩回放稳定性）；
     - `key_pick_promotes_homophone_in_engine_and_sentence`（端到端用 `Engine` 验证 `benji` 选 2 次 `本机` 登顶、`benjidizhi` 解码出 `本机地址`，且模糊音/错拼路径不吃按-key 加成）；
   - `tests/learning_e2e.rs`：
     - 新增子进程 e2e 用例：验证 `record_user_word("benji", "本机", DEFAULT_USER_WEIGHT)` 能把内置第 5 的 `本机` 立即顶到第 1；验证连续选词与改选场景；验证 `maybe_reload()` 在外部修改 `learning.tsv` 后热生效。
2. **执行验证命令**：
   - `cargo test --workspace`（在 `xime-rs/` 下）全部通过；
   - `cargo build --release` 成功；
   - 用临时只读副本（不改动宿主真实 `~/.local/state/xime/learning.tsv`）运行新编译的 `target/release/xime --query` 验证以下查询的候选排序：
     - `benji` → 第 1 候选为 `本机`
     - `jiqi` → 第 1 候选为 `机器`
     - `feishu` → 第 1 候选为 `飞书`
     - `laqu` → 第 1 候选为 `拉取`
     - `benjidizhi` → 第 1 候选包含 `本机地址`
     - `chufa` → 输出当前排名与代价对比
   - 检查 `git diff --stat`，确认无无关改动、未误改 `data/*.bin` 或宿主状态文件。
