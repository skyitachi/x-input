//! 用户学习日志：借鉴 msime 的 journal + replay 机制，但用无依赖的纯文本追加日志实现。
//!
//! 设计要点：
//! - **日志是权威数据**：`$XDG_STATE_HOME/xime/learning.tsv`（默认
//!   `~/.local/state/xime/learning.tsv`）只追加事件，重新启动/压缩后靠 replay
//!   重建内存里的选词统计、用户词和个人 bigram/trigram。
//! - **事件类型**：
//!   - `P ts key text`：选中候选上屏（key 是当时的拼音串，可空）
//!   - `U ts key text weight`：用户词 upsert（来自 CLI 或以后的手动编辑）
//!   - `D ts key text`：用户词删除（墓碑）
//!   压缩时会写入聚合快照行：`A` 选词统计、`B`/`T` 个人 bigram/trigram、
//!   `Q` 连续选词对、`U` 当前仍有效的用户词。
//! - **兼容**：首次初始化若没有 `learning.tsv` 但存在旧版 `history.tsv`，会自动
//!   迁移并改名为 `history.tsv.migrated`，旧版用户无感升级。
//! - **并发**：Wayland/DBus 多前端可能同时写；追加与压缩都通过 `flock` 独占锁
//!   （锁文件 `learning.lock`）串行化，日志写入使用 `O_APPEND`。
//! - **失败不影响打字**：学习只是锦上添花，任何文件 I/O 失败都静默降级为内存态；
//!   `XIME_HISTORY=off` / `XIME_LEARNING=off` 可关闭自动记录（读取/手动用户词仍可用）。

use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::{Mutex, OnceLock, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::fuzzy::{self, TypoKind, TypoTag};

/// 日志格式版本头（第一行）
const JOURNAL_HEADER: &str = "# xime-learning v1";
/// 内存里最多保留多少条不同文本的选词记录
const MAX_ENTRIES: usize = 5000;
/// 追加多少条选词事件后压缩一次
const COMPACT_AT: usize = 20000;
/// 选词文本超过这个字数不记录（多半是长句/整段误上屏）
const MAX_LEN: usize = 24;
/// 用户词文本最大字数
const MAX_WORD_CHARS: usize = 64;
/// 用户词/拼音键最大字节数
const MAX_KEY_LEN: usize = 64;
/// 单条历史能削减的最大代价（log10 单位）。
///
/// 引擎里词频差一个数量级 = 1.0 代价（`word_cost = LOG_TOTAL - log10(freq+1)`），
/// 所以 0.35 最多相当于 2.2 倍的频次差：足以把常打的词往前挪几位，
/// 但压不过词库的人工提频（`extra-words.txt` 那套）。
const MAX_BOOST: f32 = 0.35;
/// 次数每翻一个数量级，boost 增加这么多
const BOOST_PER_LOG: f32 = 0.15;
/// 最近一次选择的半衰期：7 天后权重减半。
const RECENCY_HALF_LIFE_SECS: f64 = 7.0 * 24.0 * 60.0 * 60.0;
/// 最近选择的额外加成上限（刚选过时；随时间指数衰减）
const RECENT_BONUS: f32 = 0.06;
/// 两词之间超过这个秒数就不算连续选词（与 msime 的 pick pair 阈值一致）
const PICK_GAP_SECS: u64 = 10;
/// 个人 bigram/trigram 的加成系数与上限（与选词历史共用 MAX_BOOST 封顶）
const PERSONAL_BOOST_PER_LOG: f32 = 0.04;
const PERSONAL_MAX_BOOST: f32 = 0.12;
/// 通过日志添加的用户词默认权重（高于内置词，与 dict.txt 一致）
pub const DEFAULT_USER_WEIGHT: u32 = 1_000_000;

// ---- 按-key 选词动态词频（标定于 dict.bin 词频分布）----
/// 每次有效按-key 选词等价叠加的动态词频
const KEY_PICK_FREQ_PER_EFF: f32 = 50_000.0;
/// 按-key 自动学习封顶，严格低于手动用户词 DEFAULT_USER_WEIGHT
const KEY_PICK_FREQ_CAP: u32 = 500_000;
/// 按-key 选词的半衰期：14 天后权重减半
const KEY_PICK_HALF_LIFE_SECS: f64 = 14.0 * 24.0 * 60.0 * 60.0;
/// 最多保留多少个不同拼音键的按-key 记录
const MAX_KEY_PICK_KEYS: usize = 4096;
/// 同键短间隔改选判定窗口（秒）
const RETYPE_CORRECTION_SECS: u64 = 15;
/// 无按-key 记录时的热路径零锁快路径标志
static HAS_KEY_PICKS: AtomicBool = AtomicBool::new(false);
/// 热重载节流间隔（毫秒）
const RELOAD_THROTTLE_MS: u64 = 1000;

#[derive(Clone, Copy, PartialEq, Eq)]
struct FileStamp {
    mtime: Option<SystemTime>,
    len: u64,
}

// ---- 错拼学习（Typo Learning）常量 ----
/// 错拼习惯比临时选词稳定：30 天半衰期。
const TYPO_HALF_LIFE_SECS: f64 = 30.0 * 24.0 * 60.0 * 60.0;
/// 1 次拒绝抵消 2 次接受（宁可少纠、绝不错纠）。
const TYPO_REJECT_WEIGHT: f32 = 2.0;
const TYPO_FUZZY_FLOOR: f32 = 1.0;
const TYPO_REPAIR_FLOOR: f32 = 2.6;
const TYPO_FUZZY_MAX_DISCOUNT: f32 = 1.0;
const TYPO_REPAIR_MAX_DISCOUNT: f32 = 1.4;
const TYPO_FUZZY_MAX_SURCHARGE: f32 = 1.5;
const TYPO_REPAIR_MAX_SURCHARGE: f32 = 2.0;
/// 原样上屏抑制：只提交过 1 次时有效 90 天。
const SUPPRESS_SINGLE_TTL_SECS: u64 = 90 * 24 * 60 * 60;
const TYPO_MAX_COUNT: u16 = 1000;
const MAX_TYPO_ENTRIES: usize = 1024;
const MAX_SUPPRESS_ENTRIES: usize = 1024;
const MAX_TYPO_INPUT: usize = 32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TypoMode {
    On = 0,
    Shadow = 1,
    Off = 2,
}

const TYPO_MODE_UNSET: u8 = 255;
static TYPO_MODE: AtomicU8 = AtomicU8::new(TYPO_MODE_UNSET);
static HAS_TYPO_STATE: AtomicBool = AtomicBool::new(false);

fn parse_typo_mode(s: Option<&str>) -> TypoMode {
    match s.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("off") | Some("0") | Some("false") | Some("no") => TypoMode::Off,
        Some("shadow") => TypoMode::Shadow,
        _ => TypoMode::On,
    }
}

fn typo_mode() -> TypoMode {
    let v = TYPO_MODE.load(Ordering::Relaxed);
    let raw = if v == TYPO_MODE_UNSET {
        let env = std::env::var("XIME_TYPO_LEARNING").ok();
        let mode = parse_typo_mode(env.as_deref());
        TYPO_MODE.store(mode as u8, Ordering::Relaxed);
        mode
    } else {
        match v {
            0 => TypoMode::On,
            1 => TypoMode::Shadow,
            _ => TypoMode::Off,
        }
    };
    raw
}

/// 仅供评估器/测试使用：覆盖错拼学习模式；`None` 恢复按环境变量重新读取。
#[doc(hidden)]
pub fn eval_set_typo_mode(mode: Option<&str>) {
    match mode {
        None => TYPO_MODE.store(TYPO_MODE_UNSET, Ordering::Relaxed),
        Some(v) => TYPO_MODE.store(parse_typo_mode(Some(v)) as u8, Ordering::Relaxed),
    }
}

fn refresh_typo_flag(st: &State) {
    HAS_TYPO_STATE.store(!st.typo.is_empty(), Ordering::Relaxed);
}

/// 用户对错拼反馈的显式事件（只在上屏路径产生）。
#[derive(Clone, Copy, Debug)]
pub enum TypoFeedback<'a> {
    Accept {
        kind: TypoKind,
        typed: &'a str,
        intended: &'a str,
    },
    Reject {
        kind: TypoKind,
        typed: &'a str,
        intended: &'a str,
    },
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct PickStat {
    count: u32,
    last: u64,
}

#[derive(Clone, Debug)]
struct UserWordEntry {
    val: &'static str,
    weight: u32,
    last: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct PickCtx {
    key: String,
    text: String,
    ts: u64,
    /// 本次选词前 picks[text].last（新增词条为 0）
    prev_pick_last: u64,
    /// 本次选词前 key_picks[key][text].last（新增词条为 0）
    prev_key_last: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct TypoStat {
    accepted: u16,
    rejected: u16,
    last: u64,
    kind: TypoKind,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct SuppressStat {
    commits: u16,
    last: u64,
}

#[derive(Default)]
struct TypoState {
    /// typed -> intended -> 接受/拒绝统计
    pairs: HashMap<String, HashMap<String, TypoStat>>,
    /// 整串输入 -> 原样上屏抑制统计
    suppressed: HashMap<String, SuppressStat>,
    pair_count: usize,
}

impl TypoState {
    fn is_empty(&self) -> bool {
        self.pairs.is_empty() && self.suppressed.is_empty()
    }

    fn sat_count(v: u32) -> u16 {
        v.min(u32::from(u16::MAX)).min(u32::from(TYPO_MAX_COUNT)) as u16
    }

    fn evict_pair(&mut self, keep: Option<(&str, &str)>) -> bool {
        let mut victim: Option<(u32, u64, String, String)> = None;
        for (typed, inner) in &self.pairs {
            for (intended, stat) in inner {
                if keep == Some((typed.as_str(), intended.as_str())) {
                    continue;
                }
                let key = (
                    u32::from(stat.accepted) + u32::from(stat.rejected),
                    stat.last,
                );
                let better = match &victim {
                    None => true,
                    Some((vcount, vlast, vt, vi)) => {
                        key < (*vcount, *vlast)
                            || (key == (*vcount, *vlast)
                                && (typed.as_str(), intended.as_str()) < (vt.as_str(), vi.as_str()))
                    }
                };
                if better {
                    victim = Some((key.0, key.1, typed.clone(), intended.clone()));
                }
            }
        }
        let Some((_, _, typed, intended)) = victim else {
            return false;
        };
        if let Some(inner) = self.pairs.get_mut(&typed) {
            inner.remove(&intended);
            if inner.is_empty() {
                self.pairs.remove(&typed);
            }
        }
        self.pair_count = self.pair_count.saturating_sub(1);
        true
    }

    fn ensure_pair_capacity(&mut self, keep: (&str, &str)) {
        while self.pair_count >= MAX_TYPO_ENTRIES {
            if !self.evict_pair(Some(keep)) {
                break;
            }
        }
    }

    fn apply_accept(&mut self, ts: u64, kind: TypoKind, typed: &str, intended: &str) -> bool {
        if !fuzzy::is_valid_typo_pair(kind, typed, intended) {
            return false;
        }
        if let Some(stat) = self.pairs.get_mut(typed).and_then(|m| m.get_mut(intended)) {
            stat.accepted = stat.accepted.saturating_add(1).min(TYPO_MAX_COUNT);
            stat.last = stat.last.max(ts);
            stat.kind = kind;
            return true;
        }
        self.ensure_pair_capacity((typed, intended));
        self.pairs.entry(typed.to_string()).or_default().insert(
            intended.to_string(),
            TypoStat {
                accepted: 1,
                rejected: 0,
                last: ts,
                kind,
            },
        );
        self.pair_count = self.pair_count.saturating_add(1);
        true
    }

    fn apply_reject(&mut self, ts: u64, kind: TypoKind, typed: &str, intended: &str) -> bool {
        if !fuzzy::is_valid_typo_pair(kind, typed, intended) {
            return false;
        }
        if let Some(stat) = self.pairs.get_mut(typed).and_then(|m| m.get_mut(intended)) {
            stat.rejected = stat.rejected.saturating_add(1).min(TYPO_MAX_COUNT);
            stat.last = stat.last.max(ts);
            stat.kind = kind;
            return true;
        }
        self.ensure_pair_capacity((typed, intended));
        self.pairs.entry(typed.to_string()).or_default().insert(
            intended.to_string(),
            TypoStat {
                accepted: 0,
                rejected: 1,
                last: ts,
                kind,
            },
        );
        self.pair_count = self.pair_count.saturating_add(1);
        true
    }

    fn apply_pair_snapshot(
        &mut self,
        last: u64,
        accepted: u16,
        rejected: u16,
        kind: TypoKind,
        typed: &str,
        intended: &str,
    ) -> bool {
        if accepted == 0 && rejected == 0 {
            return false;
        }
        if !fuzzy::is_valid_typo_pair(kind, typed, intended) {
            return false;
        }
        if !self
            .pairs
            .get(typed)
            .is_some_and(|inner| inner.contains_key(intended))
        {
            self.ensure_pair_capacity((typed, intended));
            self.pair_count = self.pair_count.saturating_add(1);
        }
        self.pairs.entry(typed.to_string()).or_default().insert(
            intended.to_string(),
            TypoStat {
                accepted: accepted.min(TYPO_MAX_COUNT),
                rejected: rejected.min(TYPO_MAX_COUNT),
                last,
                kind,
            },
        );
        true
    }

    fn apply_suppress(&mut self, ts: u64, input: &str) -> bool {
        if !valid_suppress_input(input) {
            return false;
        }
        if !self.suppressed.contains_key(input) {
            self.ensure_suppress_capacity(input);
            self.suppressed.insert(
                input.to_string(),
                SuppressStat {
                    commits: 1,
                    last: ts,
                },
            );
        } else if let Some(stat) = self.suppressed.get_mut(input) {
            stat.commits = stat.commits.saturating_add(1).min(TYPO_MAX_COUNT);
            stat.last = stat.last.max(ts);
        }
        true
    }

    fn apply_suppress_snapshot(&mut self, last: u64, commits: u16, input: &str) -> bool {
        if commits == 0 || !valid_suppress_input(input) {
            return false;
        }
        self.suppressed.insert(
            input.to_string(),
            SuppressStat {
                commits: commits.min(TYPO_MAX_COUNT),
                last,
            },
        );
        true
    }

    fn apply_unsuppress(&mut self, input: &str) -> bool {
        self.suppressed.remove(input).is_some()
    }

    fn ensure_suppress_capacity(&mut self, keep: &str) {
        while self.suppressed.len() >= MAX_SUPPRESS_ENTRIES {
            let mut victim: Option<(u16, u64, String)> = None;
            for (input, stat) in &self.suppressed {
                if input == keep {
                    continue;
                }
                let key = (stat.commits, stat.last);
                let better = match &victim {
                    None => true,
                    Some((vc, vl, vi)) => {
                        key < (*vc, *vl) || (key == (*vc, *vl) && input.as_str() < vi.as_str())
                    }
                };
                if better {
                    victim = Some((key.0, key.1, input.clone()));
                }
            }
            let Some((_, _, input)) = victim else {
                break;
            };
            self.suppressed.remove(&input);
        }
    }

    fn is_suppressed(&self, input: &str, now: u64) -> bool {
        let Some(stat) = self.suppressed.get(input) else {
            return false;
        };
        stat.commits >= 2 || now.saturating_sub(stat.last) <= SUPPRESS_SINGLE_TTL_SECS
    }
}

fn valid_suppress_input(input: &str) -> bool {
    input.len() >= 2
        && input.len() <= MAX_TYPO_INPUT
        && input.bytes().all(|b| b.is_ascii_lowercase())
}

struct State {
    /// 文本 → 选中次数/最近时间（用于候选提频，与原 history 兼容）
    picks: HashMap<String, PickStat>,
    /// 拼音键 → 文本 → 选中次数/最近时间（按-key 动态词频）
    key_picks: HashMap<String, HashMap<String, PickStat>>,
    /// 拼音键 → 用户词列表（journal 里的 U/D 以及以后从日志重建）
    user_words: HashMap<String, Vec<UserWordEntry>>,
    /// 个人 bigram：前词 → 后词 → 次数
    bigrams: HashMap<String, HashMap<String, u32>>,
    /// 个人 trigram：前前词 → 前词 → 后词 → 次数
    trigrams: HashMap<String, HashMap<String, HashMap<String, u32>>>,
    /// 连续选词对（保留在日志供后续成词/联想使用）
    pairs: HashMap<(String, String, String, String), u32>,
    /// 错拼学习状态（与选词统计严格隔离）
    typo: TypoState,
    /// 最近一次选词（用于热路径个人上下文）
    last: Option<PickCtx>,
    /// 上上次选词（同一连续链内）
    earlier: Option<PickCtx>,
    /// 本进程启动/压缩后累计的选词事件数（触发压缩）
    events: usize,
}

impl Default for State {
    fn default() -> Self {
        State {
            picks: HashMap::new(),
            key_picks: HashMap::new(),
            user_words: HashMap::new(),
            bigrams: HashMap::new(),
            trigrams: HashMap::new(),
            pairs: HashMap::new(),
            typo: TypoState::default(),
            last: None,
            earlier: None,
            events: 0,
        }
    }
}

static STORE: OnceLock<RwLock<State>> = OnceLock::new();
static ENABLED: OnceLock<bool> = OnceLock::new();
/// 仅供测试/评估器使用：非 0 时固定内部时钟，便于确定性地验证半衰期与 10s 上下文窗口。
static NOW_OVERRIDE: AtomicU64 = AtomicU64::new(0);
/// learning.tsv 文件指纹，供节流热重载判断外部修改；自身读写后同步刷新。
static FILE_STAMP: Mutex<Option<FileStamp>> = Mutex::new(None);
/// 上次 maybe_reload 检查时间（Unix 毫秒）
static LAST_RELOAD_CHECK_MS: AtomicU64 = AtomicU64::new(0);
/// 进程内追加/压缩互斥；跨进程用 `learning.lock` 上的 flock。
static IO: Mutex<()> = Mutex::new(());

fn enabled() -> bool {
    *ENABLED.get_or_init(|| {
        let v = std::env::var("XIME_LEARNING")
            .or_else(|_| std::env::var("XIME_HISTORY"))
            .ok();
        !matches!(
            v.as_deref(),
            Some("0") | Some("off") | Some("false") | Some("no")
        )
    })
}

fn base_dir() -> Option<PathBuf> {
    if let Some(d) = std::env::var_os("XDG_STATE_HOME") {
        if !d.is_empty() {
            return Some(PathBuf::from(d).join("xime"));
        }
    }
    std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state/xime"))
}

pub fn path() -> Option<PathBuf> {
    base_dir().map(|d| d.join("learning.tsv"))
}

fn legacy_path() -> Option<PathBuf> {
    base_dir().map(|d| d.join("history.tsv"))
}

fn migrated_path() -> Option<PathBuf> {
    base_dir().map(|d| d.join("history.tsv.migrated"))
}

fn lock_path() -> Option<PathBuf> {
    base_dir().map(|d| d.join("learning.lock"))
}

fn now() -> u64 {
    let fixed = NOW_OVERRIDE.load(Ordering::Relaxed);
    if fixed != 0 {
        return fixed;
    }
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn clean_field(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c == '\t' || c == '\n' || c == '\r' {
                ' '
            } else {
                c
            }
        })
        .collect()
}

fn clean_pick_key(k: &str) -> String {
    let k = clean_field(k);
    if k.len() <= MAX_KEY_LEN && k.bytes().all(|b| b.is_ascii_lowercase()) {
        k
    } else {
        String::new()
    }
}

fn normalize_pick(key: &str, text: &str) -> Option<(String, String)> {
    let text = clean_field(text);
    if text.is_empty() || text.chars().count() > MAX_LEN {
        return None;
    }
    let key = clean_pick_key(key);
    Some((key, text))
}

fn user_key_ok(k: &str) -> bool {
    !k.is_empty() && k.len() <= MAX_KEY_LEN && k.bytes().all(|b| b.is_ascii_lowercase())
}

fn intern(s: &str) -> &'static str {
    Box::leak(s.to_string().into_boxed_str())
}

fn parse_u64(s: &str) -> Option<u64> {
    s.trim().parse().ok()
}

fn parse_u32(s: &str) -> Option<u32> {
    s.trim().parse().ok()
}

impl State {
    fn ensure_key_pick_capacity(&mut self, key: &str) {
        if self.key_picks.contains_key(key) || self.key_picks.len() < MAX_KEY_PICK_KEYS {
            return;
        }
        let victim = self
            .key_picks
            .iter()
            .map(|(k, m)| (m.values().map(|e| e.last).max().unwrap_or(0), k.clone()))
            .min();
        if let Some((_, k)) = victim {
            self.key_picks.remove(&k);
        }
    }

    fn apply_pick(&mut self, ts: u64, key: &str, text: &str) {
        let Some((key, text)) = normalize_pick(key, text) else {
            return;
        };

        // 同键短间隔改选：盲打误上屏后立即回删重选，回滚前一次误选。
        let retype_prev = self.last.as_ref().and_then(|prev| {
            (!key.is_empty()
                && prev.key == key
                && prev.text != text
                && ts.saturating_sub(prev.ts) <= RETYPE_CORRECTION_SECS)
                .then(|| prev.clone())
        });
        let retype = retype_prev.is_some();
        if let Some(prev) = retype_prev {
            let mut remove_pick = false;
            if let Some(e) = self.picks.get_mut(&prev.text) {
                e.count = e.count.saturating_sub(1);
                if e.count == 0 {
                    remove_pick = true;
                } else {
                    e.last = prev.prev_pick_last;
                }
            }
            if remove_pick {
                self.picks.remove(&prev.text);
            }

            let mut remove_key = false;
            if let Some(inner) = self.key_picks.get_mut(&prev.key) {
                let mut remove_entry = false;
                if let Some(e) = inner.get_mut(&prev.text) {
                    e.count = e.count.saturating_sub(1);
                    if e.count == 0 {
                        remove_entry = true;
                    } else {
                        e.last = prev.prev_key_last;
                    }
                }
                if remove_entry {
                    inner.remove(&prev.text);
                }
                if inner.is_empty() {
                    remove_key = true;
                }
            }
            if remove_key {
                self.key_picks.remove(&prev.key);
            }
            self.earlier = None;
        }

        if !self.picks.contains_key(&text) && self.picks.len() >= MAX_ENTRIES {
            if let Some(k) = self
                .picks
                .iter()
                .min_by_key(|(_, e)| e.last)
                .map(|(k, _)| k.clone())
            {
                self.picks.remove(&k);
            }
        }
        let prev_pick_last = self.picks.get(&text).map(|e| e.last).unwrap_or(0);
        let stat = self.picks.entry(text.clone()).or_default();
        stat.count = stat.count.saturating_add(1);
        stat.last = stat.last.max(ts);

        let mut prev_key_last = 0;
        if !key.is_empty() {
            self.ensure_key_pick_capacity(&key);
            let inner = self.key_picks.entry(key.clone()).or_default();
            prev_key_last = inner.get(&text).map(|e| e.last).unwrap_or(0);
            let e = inner.entry(text.clone()).or_default();
            e.count = e.count.saturating_add(1);
            e.last = e.last.max(ts);
        }

        if !retype {
            let gap_ok = self
                .last
                .as_ref()
                .is_some_and(|p| ts.saturating_sub(p.ts) <= PICK_GAP_SECS);
            if gap_ok {
                let prev = self.last.clone().expect("gap_ok 时必有上次选词");
                self.add_bigram(&prev.text, &text);
                let pair = (
                    prev.key.clone(),
                    prev.text.clone(),
                    key.clone(),
                    text.clone(),
                );
                let e = self.pairs.entry(pair).or_insert(0);
                *e = e.saturating_add(1);
                if let Some(ear) = self.earlier.clone() {
                    if prev.ts.saturating_sub(ear.ts) <= PICK_GAP_SECS {
                        self.add_trigram(&ear.text, &prev.text, &text);
                    }
                }
                self.earlier = Some(prev);
            } else {
                self.earlier = None;
            }
        }
        self.last = Some(PickCtx {
            key,
            text,
            ts,
            prev_pick_last,
            prev_key_last,
        });
    }

    fn add_bigram(&mut self, prev: &str, word: &str) {
        let e = self
            .bigrams
            .entry(prev.to_string())
            .or_default()
            .entry(word.to_string())
            .or_insert(0);
        *e = e.saturating_add(1);
    }

    fn add_trigram(&mut self, earlier: &str, prev: &str, word: &str) {
        let e = self
            .trigrams
            .entry(earlier.to_string())
            .or_default()
            .entry(prev.to_string())
            .or_default()
            .entry(word.to_string())
            .or_insert(0);
        *e = e.saturating_add(1);
    }

    fn apply_pick_agg(&mut self, last: u64, count: u32, text: &str) {
        let text = clean_field(text);
        if text.is_empty() || text.chars().count() > MAX_LEN {
            return;
        }
        let e = self.picks.entry(text).or_default();
        e.count = e.count.saturating_add(count);
        e.last = e.last.max(last);
    }

    fn apply_user_upsert(&mut self, ts: u64, key: &str, text: &str, weight: u32) {
        let key = clean_field(key);
        let text = clean_field(text);
        if !user_key_ok(&key) || text.is_empty() || text.chars().count() > MAX_WORD_CHARS {
            return;
        }
        let list = self.user_words.entry(key).or_default();
        if let Some(e) = list.iter_mut().find(|e| e.val == text) {
            e.weight = weight.max(1);
            e.last = e.last.max(ts);
        } else {
            list.push(UserWordEntry {
                val: intern(&text),
                weight: weight.max(1),
                last: ts,
            });
        }
    }

    fn apply_user_delete(&mut self, key: &str, text: &str) {
        let key = clean_field(key);
        let text = clean_field(text);
        if let Some(list) = self.user_words.get_mut(&key) {
            list.retain(|e| e.val != text);
            if list.is_empty() {
                self.user_words.remove(&key);
            }
        }
    }

    fn apply_line(&mut self, line: &str) {
        let line = line.trim_end_matches(['\r', '\n']);
        if line.is_empty() || line.starts_with('#') {
            return;
        }
        let parts: Vec<&str> = line.split('\t').collect();
        match parts.first().copied().unwrap_or("") {
            "P" if parts.len() >= 4 => {
                if let (Some(ts), Some(text)) = (parse_u64(parts[1]), Some(parts[3])) {
                    self.apply_pick(ts, parts[2], text);
                    self.events = self.events.saturating_add(1);
                }
            }
            "U" if parts.len() >= 4 => {
                if let Some(ts) = parse_u64(parts[1]) {
                    let weight = parts
                        .get(4)
                        .and_then(|s| parse_u32(s))
                        .unwrap_or(DEFAULT_USER_WEIGHT);
                    self.apply_user_upsert(ts, parts[2], parts[3], weight);
                }
            }
            "D" if parts.len() >= 4 => {
                self.apply_user_delete(parts[2], parts[3]);
            }
            "A" if parts.len() >= 4 => {
                if let (Some(last), Some(count)) = (parse_u64(parts[1]), parse_u32(parts[2])) {
                    self.apply_pick_agg(last, count, parts[3]);
                }
            }
            "K" if parts.len() >= 5 => {
                if let (Some(last), Some(count)) = (parse_u64(parts[1]), parse_u32(parts[2])) {
                    let key = parts[3];
                    let text = clean_field(parts[4]);
                    if count > 0
                        && user_key_ok(key)
                        && !text.is_empty()
                        && text.chars().count() <= MAX_LEN
                    {
                        self.ensure_key_pick_capacity(key);
                        let e = self
                            .key_picks
                            .entry(key.to_string())
                            .or_default()
                            .entry(text)
                            .or_default();
                        e.count = e.count.saturating_add(count);
                        e.last = e.last.max(last);
                    }
                }
            }
            "B" if parts.len() >= 4 => {
                if let Some(count) = parse_u32(parts[1]) {
                    if count > 0 && !parts[2].is_empty() && !parts[3].is_empty() {
                        let e = self
                            .bigrams
                            .entry(parts[2].to_string())
                            .or_default()
                            .entry(parts[3].to_string())
                            .or_insert(0);
                        *e = e.saturating_add(count);
                    }
                }
            }
            "T" if parts.len() >= 5 => {
                if let Some(count) = parse_u32(parts[1]) {
                    if count > 0
                        && !parts[2].is_empty()
                        && !parts[3].is_empty()
                        && !parts[4].is_empty()
                    {
                        let e = self
                            .trigrams
                            .entry(parts[2].to_string())
                            .or_default()
                            .entry(parts[3].to_string())
                            .or_default()
                            .entry(parts[4].to_string())
                            .or_insert(0);
                        *e = e.saturating_add(count);
                    }
                }
            }
            "Q" if parts.len() >= 6 => {
                if let Some(count) = parse_u32(parts[1]) {
                    if count > 0 {
                        let k = (
                            parts[2].to_string(),
                            parts[3].to_string(),
                            parts[4].to_string(),
                            parts[5].to_string(),
                        );
                        let e = self.pairs.entry(k).or_insert(0);
                        *e = e.saturating_add(count);
                    }
                }
            }
            "Y" | "N" if parts.len() >= 5 => {
                let accepted = parts[0] == "Y";
                let kind = if parts[2].len() == 1 {
                    parts[2].chars().next().and_then(TypoKind::from_code)
                } else {
                    None
                };
                if let (Some(ts), Some(kind)) = (parse_u64(parts[1]), kind) {
                    let ok = if accepted {
                        self.typo.apply_accept(ts, kind, parts[3], parts[4])
                    } else {
                        self.typo.apply_reject(ts, kind, parts[3], parts[4])
                    };
                    if ok {
                        self.events = self.events.saturating_add(1);
                    }
                }
            }
            "S" if parts.len() >= 3 => {
                if let Some(ts) = parse_u64(parts[1]) {
                    if self.typo.apply_suppress(ts, parts[2]) {
                        self.events = self.events.saturating_add(1);
                    }
                }
            }
            "X" if parts.len() >= 3 => {
                if parse_u64(parts[1]).is_some() && valid_suppress_input(parts[2]) {
                    self.typo.apply_unsuppress(parts[2]);
                    self.events = self.events.saturating_add(1);
                }
            }
            "W" if parts.len() >= 7 => {
                let kind = if parts[4].len() == 1 {
                    parts[4].chars().next().and_then(TypoKind::from_code)
                } else {
                    None
                };
                if let (Some(last), Some(accepted), Some(rejected), Some(kind)) = (
                    parse_u64(parts[1]),
                    parse_u32(parts[2]),
                    parse_u32(parts[3]),
                    kind,
                ) {
                    self.typo.apply_pair_snapshot(
                        last,
                        TypoState::sat_count(accepted),
                        TypoState::sat_count(rejected),
                        kind,
                        parts[5],
                        parts[6],
                    );
                }
            }
            "Z" if parts.len() >= 4 => {
                if let (Some(last), Some(commits)) = (parse_u64(parts[1]), parse_u32(parts[2])) {
                    self.typo.apply_suppress_snapshot(
                        last,
                        TypoState::sat_count(commits),
                        parts[3],
                    );
                }
            }
            _ => {}
        }
    }
}

fn replay_lines<'a>(lines: impl Iterator<Item = &'a str>) -> State {
    let mut st = State::default();
    for line in lines {
        st.apply_line(line);
    }
    st
}

/// 旧版 `history.tsv` 解析（两种行格式都认），供迁移与单测。
fn parse_legacy_history(text: &str) -> State {
    let mut st = State::default();
    let mut map: HashMap<String, PickStat> = HashMap::new();
    for line in text.lines() {
        let line = line.trim_end_matches('\r');
        if line.is_empty() {
            continue;
        }
        let parts: Vec<&str> = line.split('\t').collect();
        let (count, last, raw_text) = match parts.as_slice() {
            [a, b] => match parse_u64(a) {
                Some(ts) => (1u32, ts, *b),
                None => continue,
            },
            [a, b, c, ..] => match (parse_u32(a), parse_u64(b)) {
                (Some(count), Some(last)) => (count, last, *c),
                _ => continue,
            },
            _ => continue,
        };
        let text = clean_field(raw_text);
        if text.is_empty() || text.chars().count() > MAX_LEN {
            continue;
        }
        let e = map.entry(text).or_default();
        e.count = e.count.saturating_add(count);
        e.last = e.last.max(last);
    }
    for (text, stat) in map {
        st.picks.insert(text, stat);
    }
    st
}

fn snapshot_lines(st: &State) -> String {
    let mut out = String::new();
    out.push_str(JOURNAL_HEADER);
    out.push('\n');

    let mut picks: Vec<_> = st.picks.iter().collect();
    picks.sort_by(|a, b| a.0.cmp(b.0));
    for (text, p) in picks {
        out.push_str(&format!("A\t{}\t{}\t{}\n", p.last, p.count, text));
    }

    let mut key_picks: Vec<_> = st.key_picks.iter().collect();
    key_picks.sort_by(|a, b| a.0.cmp(b.0));
    for (key, inner) in key_picks {
        let mut entries: Vec<_> = inner.iter().collect();
        entries.sort_by(|a, b| a.0.cmp(b.0));
        for (text, p) in entries {
            out.push_str(&format!("K\t{}\t{}\t{}\t{}\n", p.last, p.count, key, text));
        }
    }

    let mut prevs: Vec<_> = st.bigrams.iter().collect();
    prevs.sort_by(|a, b| a.0.cmp(b.0));
    for (prev, words) in prevs {
        let mut words: Vec<_> = words.iter().collect();
        words.sort_by(|a, b| a.0.cmp(b.0));
        for (word, count) in words {
            out.push_str(&format!("B\t{count}\t{prev}\t{word}\n"));
        }
    }

    let mut earliers: Vec<_> = st.trigrams.iter().collect();
    earliers.sort_by(|a, b| a.0.cmp(b.0));
    for (earlier, prevs) in earliers {
        let mut prevs: Vec<_> = prevs.iter().collect();
        prevs.sort_by(|a, b| a.0.cmp(b.0));
        for (prev, words) in prevs {
            let mut words: Vec<_> = words.iter().collect();
            words.sort_by(|a, b| a.0.cmp(b.0));
            for (word, count) in words {
                out.push_str(&format!("T\t{count}\t{earlier}\t{prev}\t{word}\n"));
            }
        }
    }

    let mut pairs: Vec<_> = st.pairs.iter().collect();
    pairs.sort_by(|a, b| a.0.cmp(b.0));
    for ((pk, pv, k, v), count) in pairs {
        out.push_str(&format!("Q\t{count}\t{pk}\t{pv}\t{k}\t{v}\n"));
    }

    let mut keys: Vec<_> = st.user_words.iter().collect();
    keys.sort_by(|a, b| a.0.cmp(b.0));
    for (key, list) in keys {
        let mut list: Vec<_> = list.iter().collect();
        list.sort_by(|a, b| a.val.cmp(b.val));
        for e in list {
            out.push_str(&format!("U\t{}\t{key}\t{}\t{}\n", e.last, e.val, e.weight));
        }
    }

    let mut typo_pairs: Vec<(&String, &String, &TypoStat)> = Vec::new();
    for (typed, inner) in &st.typo.pairs {
        for (intended, stat) in inner {
            if stat.accepted > 0 || stat.rejected > 0 {
                typo_pairs.push((typed, intended, stat));
            }
        }
    }
    typo_pairs.sort_by(|a, b| a.0.cmp(b.0).then(a.1.cmp(b.1)));
    for (typed, intended, stat) in typo_pairs {
        out.push_str(&format!(
            "W\t{}\t{}\t{}\t{}\t{typed}\t{intended}\n",
            stat.last,
            stat.accepted,
            stat.rejected,
            stat.kind.code()
        ));
    }

    let mut suppressed: Vec<(&String, &SuppressStat)> = st
        .typo
        .suppressed
        .iter()
        .filter(|(_, stat)| stat.commits > 0)
        .collect();
    suppressed.sort_by(|a, b| a.0.cmp(b.0));
    for (input, stat) in suppressed {
        out.push_str(&format!("Z\t{}\t{}\t{input}\n", stat.last, stat.commits));
    }
    out
}

fn write_snapshot_atomic(path: &Path, contents: &str) -> std::io::Result<()> {
    if let Some(d) = path.parent() {
        fs::create_dir_all(d)?;
    }
    let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
    fs::write(&tmp, contents)?;
    fs::rename(&tmp, path)?;
    Ok(())
}

fn with_lock<T>(f: impl FnOnce() -> T) -> T {
    let _io = IO.lock().unwrap_or_else(|e| e.into_inner());
    let Some(lockp) = lock_path() else { return f() };
    if let Some(d) = lockp.parent() {
        let _ = fs::create_dir_all(d);
    }
    let Ok(file) = OpenOptions::new().create(true).write(true).open(&lockp) else {
        return f();
    };
    let fd = file.as_raw_fd();
    unsafe {
        libc::flock(fd, libc::LOCK_EX);
    }
    let out = f();
    unsafe {
        libc::flock(fd, libc::LOCK_UN);
    }
    out
}

fn stamp_for_path(p: &Path) -> FileStamp {
    match fs::metadata(p) {
        Ok(md) => FileStamp {
            mtime: md.modified().ok(),
            len: md.len(),
        },
        Err(_) => FileStamp {
            mtime: None,
            len: 0,
        },
    }
}

fn current_file_stamp() -> FileStamp {
    path()
        .map(|p| stamp_for_path(&p))
        .unwrap_or(FileStamp {
            mtime: None,
            len: 0,
        })
}

fn record_file_stamp() {
    let s = current_file_stamp();
    *FILE_STAMP.lock().unwrap_or_else(|e| e.into_inner()) = Some(s);
}

fn load_from_disk_locked() -> State {
    let st = if let Some(p) = path() {
        if let Ok(text) = fs::read_to_string(&p) {
            replay_lines(text.lines())
        } else if let Some(lp) = legacy_path().filter(|lp| lp.is_file()) {
            // 首次升级：从旧版 history.tsv 迁移
            if let Ok(text) = fs::read_to_string(&lp) {
                let st = parse_legacy_history(&text);
                if write_snapshot_atomic(&p, &snapshot_lines(&st)).is_ok() {
                    if let Some(mp) = migrated_path() {
                        let _ = fs::rename(&lp, mp);
                    }
                }
                st
            } else {
                State::default()
            }
        } else {
            State::default()
        }
    } else {
        State::default()
    };
    record_file_stamp();
    st
}

/// 启动时加载学习日志（含旧 history.tsv 迁移）。返回选词文本种数。
pub fn init() -> usize {
    let st = if STORE.get().is_some() {
        State::default()
    } else {
        with_lock(load_from_disk_locked)
    };
    let n = st.picks.len();
    match STORE.get() {
        Some(store) => {
            if let Ok(mut g) = store.write() {
                if g.picks.is_empty() && !st.picks.is_empty() {
                    *g = st;
                }
            }
        }
        None => {
            let _ = STORE.set(RwLock::new(st));
        }
    }
    if let Some(store) = STORE.get() {
        if let Ok(g) = store.read() {
            refresh_typo_flag(&g);
            HAS_KEY_PICKS.store(!g.key_picks.is_empty(), Ordering::Relaxed);
        }
    }
    n
}

/// 仅供评估器/测试使用：把内部时钟固定到指定 Unix 秒；`None` 恢复系统时间。
#[doc(hidden)]
pub fn eval_set_now(now: Option<u64>) {
    NOW_OVERRIDE.store(now.unwrap_or(0), Ordering::Relaxed);
}

/// 仅供评估器/测试使用：清空内存态并从当前 `XDG_STATE_HOME` 重新加载日志。
/// 与 `init()` 不同，它会无条件替换已经加载过的状态，用于同进程切换基线/学习日志。
/// 返回重放得到的选词文本种数。
#[doc(hidden)]
pub fn eval_reload() -> usize {
    let st = with_lock(load_from_disk_locked);
    let n = st.picks.len();
    let has_typo = !st.typo.is_empty();
    let has_key_picks = !st.key_picks.is_empty();
    match STORE.get() {
        Some(store) => {
            let mut g = store.write().unwrap_or_else(|e| e.into_inner());
            *g = st;
        }
        None => {
            let _ = STORE.set(RwLock::new(st));
        }
    }
    HAS_TYPO_STATE.store(has_typo, Ordering::Relaxed);
    HAS_KEY_PICKS.store(has_key_picks, Ordering::Relaxed);
    n
}

/// 文件指纹变化时在节流窗口内热重载 learning.tsv。返回是否真的重载了内存态。
pub fn maybe_reload() -> bool {
    if NOW_OVERRIDE.load(Ordering::Relaxed) != 0 || STORE.get().is_none() {
        return false;
    }
    let Some(p) = path() else { return false };
    let t = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let last = LAST_RELOAD_CHECK_MS.load(Ordering::Relaxed);
    if last != 0 && t.saturating_sub(last) < RELOAD_THROTTLE_MS {
        return false;
    }
    LAST_RELOAD_CHECK_MS.store(t, Ordering::Relaxed);
    let current = stamp_for_path(&p);
    {
        let cached = FILE_STAMP.lock().unwrap_or_else(|e| e.into_inner());
        if *cached == Some(current) {
            return false;
        }
    }
    let st = with_lock(load_from_disk_locked);
    let has_typo = !st.typo.is_empty();
    let has_key_picks = !st.key_picks.is_empty();
    let Some(store) = STORE.get() else {
        return false;
    };
    {
        let mut g = store.write().unwrap_or_else(|e| e.into_inner());
        *g = st;
    }
    HAS_TYPO_STATE.store(has_typo, Ordering::Relaxed);
    HAS_KEY_PICKS.store(has_key_picks, Ordering::Relaxed);
    true
}

fn append_payload_and_maybe_compact(payload: &str, need_compact: bool) {
    let Some(p) = path() else { return };
    let compacted = with_lock(|| {
        if let Some(d) = p.parent() {
            let _ = fs::create_dir_all(d);
        }
        let need_header = fs::metadata(&p).map(|m| m.len() == 0).unwrap_or(true);
        let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&p) else {
            return false;
        };
        let body = if need_header {
            format!("{JOURNAL_HEADER}\n{payload}")
        } else {
            payload.to_string()
        };
        if f.write_all(body.as_bytes()).is_err() {
            return false;
        }
        if need_compact {
            // 压缩时从磁盘重放，把另一个前端刚追加的事件也一起收进快照
            if let Ok(text) = fs::read_to_string(&p) {
                let snap = snapshot_lines(&replay_lines(text.lines()));
                if write_snapshot_atomic(&p, &snap).is_ok() {
                    record_file_stamp();
                    return true;
                }
            }
        }
        // 仍在 flock 内刷新指纹：避免把并发外部写入误记成当前进程自身写入。
        record_file_stamp();
        false
    });
    if compacted {
        if let Some(store) = STORE.get() {
            if let Ok(mut g) = store.write() {
                g.events = 0;
            }
        }
    }
}

fn validate_feedback(fb: TypoFeedback<'_>) -> Option<(bool, TypoKind, &str, &str)> {
    match fb {
        TypoFeedback::Accept {
            kind,
            typed,
            intended,
        } => fuzzy::is_valid_typo_pair(kind, typed, intended)
            .then_some((true, kind, typed, intended)),
        TypoFeedback::Reject {
            kind,
            typed,
            intended,
        } => fuzzy::is_valid_typo_pair(kind, typed, intended)
            .then_some((false, kind, typed, intended)),
    }
}

/// 记录一次候选选词（key 为当时的拼音串，可空）。
pub fn record_pick(key: &str, text: &str) {
    record_pick_with_typo(key, text, None);
}

/// 记录一次中文选词，并在同一次加锁/追加写里带上错拼反馈事件。
/// 错拼事件与 `P` 共用一次 `write_all`，多进程并发时不会交错成半行。
pub fn record_pick_with_typo(key: &str, text: &str, typo: Option<TypoFeedback<'_>>) {
    if !enabled() {
        return;
    }
    let Some(store) = STORE.get() else { return };
    let Some((key, text)) = normalize_pick(key, text) else {
        return;
    };
    let ts = now();
    let feedback = match typo {
        Some(fb) if typo_mode() != TypoMode::Off => validate_feedback(fb),
        _ => None,
    };
    let (need_compact, applied, has_key_picks) = {
        let mut g = match store.write() {
            Ok(g) => g,
            Err(e) => e.into_inner(),
        };
        g.apply_pick(ts, &key, &text);
        g.events = g.events.saturating_add(1);
        let mut applied = false;
        if let Some((accepted, kind, typed, intended)) = feedback {
            applied = if accepted {
                g.typo.apply_accept(ts, kind, typed, intended)
            } else {
                g.typo.apply_reject(ts, kind, typed, intended)
            };
            if applied {
                g.events = g.events.saturating_add(1);
            }
        }
        (
            g.events >= COMPACT_AT,
            applied,
            !g.key_picks.is_empty(),
        )
    };
    HAS_KEY_PICKS.store(has_key_picks, Ordering::Relaxed);
    if applied {
        HAS_TYPO_STATE.store(true, Ordering::Relaxed);
    }
    let mut payload = format!("P\t{ts}\t{key}\t{text}\n");
    if applied {
        if let Some((accepted, kind, typed, intended)) = feedback {
            payload.push_str(&format!(
                "{}\t{ts}\t{}\t{typed}\t{intended}\n",
                if accepted { "Y" } else { "N" },
                kind.code()
            ));
        }
    }
    append_payload_and_maybe_compact(&payload, need_compact);
}

/// 记录一次原样上屏抑制（S 事件）。只在存在纠错候选时由 session 调用。
pub fn record_typo_suppress(input: &str) {
    if !enabled() || typo_mode() == TypoMode::Off {
        return;
    }
    if !valid_suppress_input(input) {
        return;
    }
    let Some(store) = STORE.get() else { return };
    let ts = now();
    let need_compact = {
        let mut g = match store.write() {
            Ok(g) => g,
            Err(e) => e.into_inner(),
        };
        if !g.typo.apply_suppress(ts, input) {
            return;
        }
        g.events = g.events.saturating_add(1);
        g.events >= COMPACT_AT
    };
    HAS_TYPO_STATE.store(true, Ordering::Relaxed);
    let payload = format!("S\t{ts}\t{input}\n");
    append_payload_and_maybe_compact(&payload, need_compact);
}

/// 写入/更新一个用户词（U 事件）。返回是否实际接受了该操作。
pub fn record_user_word(key: &str, text: &str, weight: u32) -> bool {
    let key = clean_field(key);
    let text = clean_field(text);
    if !user_key_ok(&key) || text.is_empty() || text.chars().count() > MAX_WORD_CHARS {
        return false;
    }
    let ts = now();
    let payload = format!("U\t{ts}\t{key}\t{text}\t{}\n", weight.max(1));
    if let Some(store) = STORE.get() {
        let mut g = match store.write() {
            Ok(g) => g,
            Err(e) => e.into_inner(),
        };
        g.apply_user_upsert(ts, &key, &text, weight.max(1));
    }
    append_payload_and_maybe_compact(&payload, false);
    true
}

/// 从学习日志中删除一个用户词（D 事件）。返回是否有删除动作。
pub fn delete_user_word(key: &str, text: &str) -> bool {
    let key = clean_field(key);
    let text = clean_field(text);
    if !user_key_ok(&key) || text.is_empty() {
        return false;
    }
    let ts = now();
    let mut existed = false;
    if let Some(store) = STORE.get() {
        let mut g = match store.write() {
            Ok(g) => g,
            Err(e) => e.into_inner(),
        };
        existed = g
            .user_words
            .get(&key)
            .is_some_and(|list| list.iter().any(|e| e.val == text));
        g.apply_user_delete(&key, &text);
    }
    let payload = format!("D\t{ts}\t{key}\t{text}\n");
    append_payload_and_maybe_compact(&payload, false);
    existed
}

/// 按拼音键精确匹配用户词；回调参数为（词形、权重、key 长度）。
pub fn user_words_exact(p: &str, mut f: impl FnMut(&'static str, u32, usize)) {
    let Some(store) = STORE.get() else { return };
    let g = match store.read() {
        Ok(g) => g,
        Err(e) => e.into_inner(),
    };
    if let Some(list) = g.user_words.get(p) {
        for e in list {
            f(e.val, e.weight, p.len());
        }
    }
}

/// 按前缀匹配用户词（用于尾部补全）。
pub fn user_words_prefix(p: &str, max_extra: usize, mut f: impl FnMut(&'static str, u32, usize)) {
    let Some(store) = STORE.get() else { return };
    let g = match store.read() {
        Ok(g) => g,
        Err(e) => e.into_inner(),
    };
    for (key, list) in &g.user_words {
        let kl = key.len();
        if kl > p.len() && kl - p.len() <= max_extra && key.starts_with(p) {
            for e in list {
                f(e.val, e.weight, kl);
            }
        }
    }
}

fn typo_decay(last: u64, now: u64) -> f32 {
    if last == 0 {
        return 1.0;
    }
    let age = now.saturating_sub(last);
    (0.5_f64.powf(age as f64 / TYPO_HALF_LIFE_SECS)) as f32
}

/// 解码期错拼查询视图：整次近似枚举只持一次读锁。
pub struct TypoReader<'a> {
    state: Option<&'a TypoState>,
    now: u64,
}

impl TypoReader<'_> {
    /// 返回该错拼变体的当前惩罚；`None` 表示该变体已被用户连续拒绝，应跳过。
    pub fn penalty(
        &self,
        kind: TypoKind,
        typed: &str,
        intended: &str,
        allow_discount: bool,
    ) -> Option<f32> {
        let base = kind.base_penalty();
        // 双字母修复恒用静态价，保护 nh/zg 这类简拼。
        if !kind.is_fuzzy() && typed.len() < 3 {
            return Some(base);
        }
        let Some(state) = self.state else {
            return Some(base);
        };
        let Some(stat) = state.pairs.get(typed).and_then(|m| m.get(intended)) else {
            return Some(base);
        };
        if stat.kind != kind {
            return Some(base);
        }
        let decay = typo_decay(stat.last, self.now);
        let a_eff = f32::from(stat.accepted) * decay;
        let r_eff = f32::from(stat.rejected) * decay;
        if r_eff >= 3.0 && a_eff < 0.5 {
            return None;
        }
        if a_eff > TYPO_REJECT_WEIGHT * r_eff {
            if !allow_discount {
                return Some(base);
            }
            let net = a_eff - TYPO_REJECT_WEIGHT * r_eff;
            let ratio = ((1.0 + net).ln() / 3.0).min(1.0);
            let (max_discount, floor) = if kind.is_fuzzy() {
                (TYPO_FUZZY_MAX_DISCOUNT, TYPO_FUZZY_FLOOR)
            } else {
                (TYPO_REPAIR_MAX_DISCOUNT, TYPO_REPAIR_FLOOR)
            };
            return Some((base - max_discount * ratio).max(floor));
        }
        if r_eff > 0.0 {
            let excess = TYPO_REJECT_WEIGHT * r_eff - a_eff;
            if excess > 0.0 {
                let ratio = ((1.0 + excess).ln() / 2.0).min(1.0);
                let max_surcharge = if kind.is_fuzzy() {
                    TYPO_FUZZY_MAX_SURCHARGE
                } else {
                    TYPO_REPAIR_MAX_SURCHARGE
                };
                return Some(base + max_surcharge * ratio);
            }
        }
        Some(base)
    }

    pub fn suppressed(&self, input: &str) -> bool {
        self.state
            .is_some_and(|state| state.is_suppressed(input, self.now))
    }
}

/// 当前输入串是否被用户原样上屏抑制（仅 On 模式生效，影子模式只记账）。
pub fn is_typo_suppressed(input: &str) -> bool {
    if typo_mode() != TypoMode::On || !HAS_TYPO_STATE.load(Ordering::Relaxed) {
        return false;
    }
    let Some(store) = STORE.get() else {
        return false;
    };
    let g = match store.read() {
        Ok(g) => g,
        Err(e) => e.into_inner(),
    };
    g.typo.is_suppressed(input, now())
}

/// 在只持一次读锁的情况下查询错拼惩罚；无状态时走零锁快路径。
pub fn with_typo_reader<R>(f: impl FnOnce(&TypoReader<'_>) -> R) -> R {
    let now = now();
    if typo_mode() != TypoMode::On || !HAS_TYPO_STATE.load(Ordering::Relaxed) {
        return f(&TypoReader { state: None, now });
    }
    let Some(store) = STORE.get() else {
        return f(&TypoReader { state: None, now });
    };
    let g = match store.read() {
        Ok(g) => g,
        Err(e) => e.into_inner(),
    };
    f(&TypoReader {
        state: Some(&g.typo),
        now,
    })
}

fn recency_factor(last: u64, now: u64) -> f32 {
    let age = now.saturating_sub(last);
    (0.5_f64.powf(age as f64 / RECENCY_HALF_LIFE_SECS)) as f32
}

/// 次数 + 最近度换算成代价削减量。没有记录返回 0。
///
/// `last == 0` 表示没有时间戳（老数据/手写），只按次数算，不给最近加成。
fn boost_of(count: u32, last: u64, now: u64) -> f32 {
    if count == 0 {
        return 0.0;
    }
    if last == 0 {
        return (((count as f32) + 1.0).log10() * BOOST_PER_LOG).min(MAX_BOOST);
    }
    let decay = recency_factor(last, now);
    let effective = count as f32 * decay;
    let count_boost = ((effective + 1.0).log10()) * BOOST_PER_LOG;
    let recent_boost = RECENT_BONUS * decay;
    (count_boost + recent_boost).min(MAX_BOOST)
}

fn personal_boost(count: u32) -> f32 {
    if count == 0 {
        0.0
    } else {
        (((count as f32) + 1.0).log10() * PERSONAL_BOOST_PER_LOG).min(PERSONAL_MAX_BOOST)
    }
}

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

/// 给精确查表命中的候选原地叠加按-key 动态词频并维持降序；`val_id` 不变。
pub fn apply_key_pick_boosts(key: &str, hits: &mut [crate::dict::Hit]) {
    if key.is_empty() || hits.is_empty() || !HAS_KEY_PICKS.load(Ordering::Relaxed) {
        return;
    }
    let Some(store) = STORE.get() else { return };
    let g = match store.read() {
        Ok(g) => g,
        Err(e) => e.into_inner(),
    };
    let Some(inner) = g.key_picks.get(key) else {
        return;
    };
    let now = now();
    let mut changed = false;
    for h in hits.iter_mut() {
        if let Some(stat) = inner.get(h.val) {
            let bonus = key_pick_bonus(stat.count, stat.last, now);
            if bonus > 0 {
                h.freq = h.freq.saturating_add(bonus);
                changed = true;
            }
        }
    }
    if changed {
        hits.sort_by(|a, b| b.freq.cmp(&a.freq));
    }
}

fn rerank_with(state: &State, cands: &mut Vec<String>, cost: &mut Vec<f32>, now: u64) {
    rerank_with_origins_inner(state, "", cands, cost, None, now);
}

fn rerank_with_origins_inner(
    state: &State,
    key: &str,
    cands: &mut Vec<String>,
    cost: &mut Vec<f32>,
    mut origins: Option<&mut [Option<TypoTag>]>,
    now: u64,
) {
    if cands.len() < 2
        || cands.len() != cost.len()
        || (state.picks.is_empty()
            && state.key_picks.is_empty()
            && state.bigrams.is_empty()
            && state.trigrams.is_empty())
    {
        return;
    }
    if let Some(slice) = origins.as_deref() {
        if slice.len() != cands.len() {
            origins = None;
        }
    }
    let active = state
        .last
        .as_ref()
        .filter(|lp| !lp.text.is_empty() && now.saturating_sub(lp.ts) <= PICK_GAP_SECS);
    let earlier_active = active.and_then(|lp| {
        state
            .earlier
            .as_ref()
            .filter(|e| lp.ts.saturating_sub(e.ts) <= PICK_GAP_SECS)
    });
    let mut adjusted: Vec<f32> = Vec::with_capacity(cands.len());
    let mut changed = false;
    for (i, c) in cands.iter().enumerate() {
        // 已在 exact_into 词图阶段吃过按-key 线性词频加成的候选，此处不再叠加
        // 全局 picks 减免，避免重复计分（仍保留个人上下文加成）。
        // 必须确认该 (key, 文本) 确实是静态词库单条目：整句解码产物并未在
        // exact_into 中加频，仍需保留全局 picks 重排。
        let boosted_by_key = !key.is_empty()
            && state
                .key_picks
                .get(key)
                .is_some_and(|m| m.contains_key(c.as_str()))
            && crate::dict::contains_exact(key, c);
        let mut b = if boosted_by_key {
            0.0
        } else {
            state
                .picks
                .get(c.as_str())
                .map(|e| boost_of(e.count, e.last, now))
                .unwrap_or(0.0)
        };
        if let Some(lp) = active {
            let bg = state
                .bigrams
                .get(&lp.text)
                .and_then(|m| m.get(c))
                .copied()
                .unwrap_or(0);
            let tg = earlier_active
                .and_then(|e| {
                    state
                        .trigrams
                        .get(&e.text)
                        .and_then(|m| m.get(&lp.text))
                        .and_then(|m| m.get(c))
                        .copied()
                })
                .unwrap_or(0);
            let pc = bg.saturating_add(tg.saturating_mul(2));
            if pc > 0 {
                b = (b + personal_boost(pc)).min(MAX_BOOST);
            }
        }
        if b > 0.0 {
            changed = true;
        }
        adjusted.push(cost[i] - b);
    }
    if !changed {
        return;
    }
    // 字面首选保护：重排前 cands[0] 是字面候选时，错误拼候选不得借历史提频越到它前面。
    if let Some(slice) = origins.as_deref() {
        if slice.first().is_some_and(|o| o.is_none()) {
            let bound = adjusted[0] + 1e-4;
            for (i, adj) in adjusted.iter_mut().enumerate() {
                if slice.get(i).is_some_and(|o| o.is_some()) && *adj < bound {
                    *adj = bound;
                }
            }
        }
    }
    let mut order: Vec<(f32, usize)> = adjusted
        .into_iter()
        .enumerate()
        .map(|(i, v)| (v, i))
        .collect();
    order.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    let mut old: Vec<Option<String>> = std::mem::take(cands).into_iter().map(Some).collect();
    let old_cost = std::mem::take(cost);
    let old_orig: Vec<Option<TypoTag>> = origins
        .as_deref()
        .map(|slice| slice.iter().copied().collect())
        .unwrap_or_default();
    cands.reserve(old.len());
    cost.reserve(old_cost.len());
    let mut new_orig: Vec<Option<TypoTag>> = Vec::with_capacity(old_cost.len());
    for (v, i) in order {
        if let Some(s) = old[i].take() {
            cands.push(s);
            cost.push(v);
            if origins.is_some() {
                new_orig.push(old_orig.get(i).copied().flatten());
            }
        }
    }
    if let Some(slice) = origins.as_deref_mut() {
        for (dst, src) in slice.iter_mut().zip(new_orig) {
            *dst = src;
        }
    }
}

/// 候选产出后调用：按选词历史 + 最近度 + 个人 bigram/trigram 小幅重排。
pub fn rerank(_key: &str, cands: &mut Vec<String>, cost: &mut Vec<f32>) {
    if cands.len() < 2 {
        return;
    }
    let Some(store) = STORE.get() else { return };
    let g = match store.read() {
        Ok(g) => g,
        Err(e) => e.into_inner(),
    };
    rerank_with(&g, cands, cost, now());
}

/// 与 [`rerank`] 相同，同时保持候选来源元数据与候选对齐，并启用字面首选保护护栏。
pub fn rerank_with_origins(
    key: &str,
    cands: &mut Vec<String>,
    cost: &mut Vec<f32>,
    origins: &mut Option<Box<Vec<Option<TypoTag>>>>,
) {
    if cands.len() < 2 {
        return;
    }
    let Some(store) = STORE.get() else { return };
    let g = match store.read() {
        Ok(g) => g,
        Err(e) => e.into_inner(),
    };
    let slice = origins.as_deref_mut().map(|v| v.as_mut_slice());
    rerank_with_origins_inner(&g, key, cands, cost, slice, now());
}

/// 次数最高的 n 条，供 `xime --history` 查看。返回 (文本, 次数, 最近时间)。
pub fn top(n: usize) -> Vec<(String, u32, u64)> {
    let mut v: Vec<(String, u32, u64)> = if let Some(store) = STORE.get() {
        let g = match store.read() {
            Ok(g) => g,
            Err(e) => e.into_inner(),
        };
        g.picks
            .iter()
            .map(|(k, e)| (k.clone(), e.count, e.last))
            .collect()
    } else {
        let st = with_lock(load_from_disk_locked);
        st.picks
            .iter()
            .map(|(k, e)| (k.clone(), e.count, e.last))
            .collect()
    };
    v.sort_by(|a, b| b.1.cmp(&a.1).then(b.2.cmp(&a.2)));
    v.truncate(n);
    v
}

/// 学习日志摘要：(用户词条数, 个人 bigram 条数, 个人 trigram 条数)。
pub fn summary() -> (usize, usize, usize) {
    let Some(store) = STORE.get() else {
        return (0, 0, 0);
    };
    let g = match store.read() {
        Ok(g) => g,
        Err(e) => e.into_inner(),
    };
    let uw = g.user_words.values().map(|v| v.len()).sum();
    let bg = g.bigrams.values().map(|m| m.len()).sum();
    let tg = g
        .trigrams
        .values()
        .map(|m| m.values().map(|x| x.len()).sum::<usize>())
        .sum();
    (uw, bg, tg)
}

/// 错拼学习摘要：(错拼对数, 抑制条目数)。
pub fn typo_summary() -> (usize, usize) {
    let Some(store) = STORE.get() else {
        return (0, 0);
    };
    let g = match store.read() {
        Ok(g) => g,
        Err(e) => e.into_inner(),
    };
    (g.typo.pair_count, g.typo.suppressed.len())
}

/// 清空学习日志与内存态，成功返回 true。
pub fn clear() -> bool {
    let mut ok = true;
    with_lock(|| {
        for p in [path(), legacy_path(), migrated_path()]
            .into_iter()
            .flatten()
        {
            match fs::remove_file(&p) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => ok = false,
            }
        }
        record_file_stamp();
    });
    if let Some(store) = STORE.get() {
        if let Ok(mut g) = store.write() {
            *g = State::default();
        }
    }
    HAS_TYPO_STATE.store(false, Ordering::Relaxed);
    HAS_KEY_PICKS.store(false, Ordering::Relaxed);
    ok
}

/// 只清空错拼学习与抑制数据，保留选词提频、个人 n-gram 与用户词。
pub fn clear_typos() -> bool {
    let mut ok = true;
    with_lock(|| {
        let mut st = load_from_disk_locked();
        st.typo = TypoState::default();
        let Some(p) = path() else {
            ok = false;
            return;
        };
        if p.is_file() {
            if write_snapshot_atomic(&p, &snapshot_lines(&st)).is_ok() {
                record_file_stamp();
            } else {
                ok = false;
            }
        }
    });
    if let Some(store) = STORE.get() {
        if let Ok(mut g) = store.write() {
            g.typo = TypoState::default();
        }
    }
    HAS_TYPO_STATE.store(false, Ordering::Relaxed);
    ok
}

/// 为某个整串输入写入解除抑制墓碑（X 事件）。返回是否记录了有效输入。
pub fn unsuppress_typo(input: &str) -> bool {
    if !valid_suppress_input(input) {
        return false;
    }
    let Some(store) = STORE.get() else {
        return false;
    };
    let ts = now();
    let remaining = {
        let mut g = match store.write() {
            Ok(g) => g,
            Err(e) => e.into_inner(),
        };
        g.typo.apply_unsuppress(input);
        !g.typo.is_empty()
    };
    HAS_TYPO_STATE.store(remaining, Ordering::Relaxed);
    let payload = format!("X\t{ts}\t{input}\n");
    append_payload_and_maybe_compact(&payload, false);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_700_000_000;

    fn entry(count: u32) -> PickStat {
        PickStat { count, last: 0 }
    }

    fn entry_at(count: u32, last: u64) -> PickStat {
        PickStat { count, last }
    }

    #[test]
    fn boost_grows_with_count_but_is_capped() {
        assert_eq!(boost_of(0, NOW, NOW), 0.0);
        assert!(boost_of(1, NOW, NOW) > 0.0);
        assert!(boost_of(10, NOW, NOW) > boost_of(1, NOW, NOW));
        assert!(boost_of(100, NOW, NOW) > boost_of(10, NOW, NOW));
        assert!(boost_of(1_000_000, NOW, NOW) <= MAX_BOOST);
        assert!((boost_of(1_000_000, NOW, NOW) - MAX_BOOST).abs() < 1e-6);
    }

    #[test]
    fn recency_decays_boost_by_half_life() {
        let day = 24 * 60 * 60;
        let fresh = boost_of(10, NOW, NOW);
        let week = boost_of(10, NOW - 7 * day, NOW);
        let two_weeks = boost_of(10, NOW - 14 * day, NOW);
        let month = boost_of(10, NOW - 30 * day, NOW);
        assert!(fresh > week && week > two_weeks && two_weeks > month);
        let expected_week = ((5.0_f32 + 1.0).log10() * BOOST_PER_LOG) + RECENT_BONUS * 0.5;
        assert!((week - expected_week).abs() < 1e-5);
        assert!((boost_of(10, NOW + 1000, NOW) - fresh).abs() < 1e-6);
        assert!(boost_of(10, 0, NOW) > 0.0);
        assert!((boost_of(10, 0, NOW) - ((11.0_f32).log10() * BOOST_PER_LOG)).abs() < 1e-6);
    }

    #[test]
    fn parse_and_replay_picks_with_transitions() {
        let text = "\
P\t1000\tnihao\t你好
P\t1004\tshijie\t世界
P\t1009\tni\t你
P\t1200\thao\t好
";
        let st = replay_lines(text.lines());
        assert_eq!(st.picks.get("你好").map(|e| e.count), Some(1));
        assert_eq!(st.bigrams.get("你好").and_then(|m| m.get("世界")), Some(&1));
        assert_eq!(
            st.trigrams
                .get("你好")
                .and_then(|m| m.get("世界"))
                .and_then(|m| m.get("你")),
            Some(&1)
        );
        // 间隔 191s 超过 10s，不建立 你 -> 好 的转移
        assert!(st.bigrams.get("你").and_then(|m| m.get("好")).is_none());
        assert_eq!(st.events, 4);
        assert_eq!(
            st.pairs.get(&(
                "nihao".into(),
                "你好".into(),
                "shijie".into(),
                "世界".into()
            )),
            Some(&1)
        );
    }

    #[test]
    fn snapshot_roundtrip_is_stable() {
        let mut st = State::default();
        st.apply_pick(1000, "nihao", "你好");
        st.apply_pick(1002, "shijie", "世界");
        st.apply_pick(1004, "ni", "你");
        st.apply_user_upsert(1005, "shijie", "视界", 555);
        st.apply_pick_agg(900, 40, "利好");
        let snap = snapshot_lines(&st);
        let reparsed = replay_lines(snap.lines());
        assert_eq!(snapshot_lines(&reparsed), snap);
        assert_eq!(
            reparsed
                .user_words
                .get("shijie")
                .and_then(|l| l.first())
                .map(|e| e.weight),
            Some(555)
        );
        assert_eq!(reparsed.picks.get("利好").map(|e| e.count), Some(40));
    }

    #[test]
    fn user_word_upsert_delete_replay() {
        let text = "\
U\t1\tni\t妮\t100
U\t2\tni\t妮\t200
U\t3\tni\t你\t300
D\t4\tni\t妮
";
        let st = replay_lines(text.lines());
        let list = st.user_words.get("ni").expect("仍有用户词");
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].val, "你");
        assert_eq!(list[0].weight, 300);
    }

    #[test]
    fn legacy_history_parser_reads_both_formats() {
        let st = parse_legacy_history("1700000000\t你好\n1700000001\t你好\n7\t1700000002\t世界\n");
        assert_eq!(
            st.picks.get("你好").map(|e| (e.count, e.last)),
            Some((2, 1_700_000_001))
        );
        assert_eq!(
            st.picks.get("世界").map(|e| (e.count, e.last)),
            Some((7, 1_700_000_002))
        );
    }

    #[test]
    fn rerank_promotes_frequent_word() {
        let mut st = State::default();
        st.picks.insert("我们".to_string(), entry(40));
        let mut cands: Vec<String> = ["他们", "我们", "你们"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let mut cost = vec![1.00, 1.10, 1.20];
        rerank_with(&st, &mut cands, &mut cost, NOW);
        assert_eq!(cands[0], "我们", "常打的词应该被提到第一");
        assert!(cost[0] < cost[1]);
    }

    #[test]
    fn rerank_keeps_order_without_history() {
        let st = State::default();
        let mut cands: Vec<String> = ["甲", "乙", "丙"].iter().map(|s| s.to_string()).collect();
        let mut cost = vec![1.0, 2.0, 3.0];
        rerank_with(&st, &mut cands, &mut cost, NOW);
        assert_eq!(cands, ["甲", "乙", "丙"]);
        assert_eq!(cost, [1.0, 2.0, 3.0]);
    }

    #[test]
    fn rerank_does_not_resurrect_weak_candidates() {
        let mut st = State::default();
        st.picks.insert("乙".to_string(), entry(2));
        let mut cands: Vec<String> = ["甲", "乙", "丙"].iter().map(|s| s.to_string()).collect();
        let mut cost = vec![1.0, 5.0, 6.0];
        rerank_with(&st, &mut cands, &mut cost, NOW);
        assert_eq!(cands[0], "甲");
    }

    #[test]
    fn rerank_prefers_recently_selected_on_tie() {
        let day = 24 * 60 * 60;
        let mut st = State::default();
        st.picks
            .insert("旧".to_string(), entry_at(20, NOW - 30 * day));
        st.picks.insert("新".to_string(), entry_at(20, NOW));
        let mut cands: Vec<String> = ["旧", "新"].iter().map(|s| s.to_string()).collect();
        let mut cost = vec![1.0, 1.0];
        rerank_with(&st, &mut cands, &mut cost, NOW);
        assert_eq!(cands, ["新", "旧"], "同样次数时最近选过的应该排前面");
    }

    #[test]
    fn rerank_old_frequent_still_beats_single_recent_selection() {
        let day = 24 * 60 * 60;
        let mut st = State::default();
        st.picks
            .insert("高频".to_string(), entry_at(100, NOW - 30 * day));
        st.picks.insert("刚选".to_string(), entry_at(1, NOW));
        let mut cands: Vec<String> = ["刚选", "高频"].iter().map(|s| s.to_string()).collect();
        let mut cost = vec![1.0, 1.0];
        rerank_with(&st, &mut cands, &mut cost, NOW);
        assert_eq!(cands, ["高频", "刚选"]);
    }

    #[test]
    fn rerank_is_stable_on_ties() {
        let mut st = State::default();
        st.picks.insert("乙".to_string(), entry(40));
        st.picks.insert("丙".to_string(), entry(40));
        let mut cands: Vec<String> = ["甲", "乙", "丙"].iter().map(|s| s.to_string()).collect();
        let mut cost = vec![0.5, 1.0, 1.0];
        rerank_with(&st, &mut cands, &mut cost, NOW);
        assert_eq!(cands[0], "甲");
        assert_eq!(cands[1], "乙");
        assert_eq!(cands[2], "丙");
    }

    #[test]
    fn personal_bigram_boosts_next_word_only_when_recent() {
        let mut st = State::default();
        st.last = Some(PickCtx {
            key: "wo".into(),
            text: "我".into(),
            ts: NOW,
            prev_pick_last: 0,
            prev_key_last: 0,
        });
        st.add_bigram("我", "想");
        let mut cands: Vec<String> = ["你", "想"].iter().map(|s| s.to_string()).collect();
        let mut cost = vec![1.0, 1.0];
        rerank_with(&st, &mut cands, &mut cost, NOW + 2);
        assert_eq!(cands[0], "想", "刚选过「我」之后应把「想」往前排");
        // 超过 10s 的旧上下文不再生效
        let mut cands2: Vec<String> = ["你", "想"].iter().map(|s| s.to_string()).collect();
        let mut cost2 = vec![1.0, 1.0];
        rerank_with(&st, &mut cands2, &mut cost2, NOW + PICK_GAP_SECS + 1);
        assert_eq!(cands2, ["你", "想"]);
    }

    #[test]
    fn personal_trigram_boosts_expected_next_word() {
        let mut st = State::default();
        st.earlier = Some(PickCtx {
            key: "wo".into(),
            text: "我".into(),
            ts: NOW - 1,
            prev_pick_last: 0,
            prev_key_last: 0,
        });
        st.last = Some(PickCtx {
            key: "xiang".into(),
            text: "想".into(),
            ts: NOW,
            prev_pick_last: 0,
            prev_key_last: 0,
        });
        st.add_trigram("我", "想", "去");
        let mut cands: Vec<String> = ["你", "去"].iter().map(|s| s.to_string()).collect();
        let mut cost = vec![1.0, 1.0];
        rerank_with(&st, &mut cands, &mut cost, NOW + 1);
        assert_eq!(cands[0], "去");
    }

    #[test]
    fn typo_penalty_rewards_accept_and_enforces_floors() {
        let mut st = State::default();
        for _ in 0..100 {
            assert!(st.typo.apply_accept(NOW, TypoKind::Fuzzy, "si", "shi"));
            assert!(st.typo.apply_accept(NOW, TypoKind::Neighbor, "hap", "hao"));
        }
        let reader = TypoReader {
            state: Some(&st.typo),
            now: NOW,
        };
        let fuzzy = reader.penalty(TypoKind::Fuzzy, "si", "shi", true).unwrap();
        let repair = reader
            .penalty(TypoKind::Neighbor, "hap", "hao", true)
            .unwrap();
        assert!((fuzzy - TYPO_FUZZY_FLOOR).abs() < 1e-5, "{fuzzy}");
        assert!((repair - TYPO_REPAIR_FLOOR).abs() < 1e-5, "{repair}");
        assert!(repair > fuzzy);
    }

    #[test]
    fn typo_reject_blocks_variant_and_surcharges() {
        let mut st = State::default();
        for _ in 0..3 {
            assert!(st.typo.apply_reject(NOW, TypoKind::Fuzzy, "si", "shi"));
        }
        let reader = TypoReader {
            state: Some(&st.typo),
            now: NOW,
        };
        assert_eq!(
            reader.penalty(TypoKind::Fuzzy, "si", "shi", true),
            None,
            "连续拒绝且无接受时应跳过该变体"
        );

        let mut st = State::default();
        assert!(st.typo.apply_reject(NOW, TypoKind::Fuzzy, "si", "shi"));
        let reader = TypoReader {
            state: Some(&st.typo),
            now: NOW,
        };
        let pen = reader.penalty(TypoKind::Fuzzy, "si", "shi", true).unwrap();
        assert!(
            pen > crate::fuzzy::FUZZY_PENALTY && pen <= 3.5 + 1e-5,
            "{pen}"
        );
    }

    #[test]
    fn typo_penalty_decays_over_time() {
        let day = 24 * 60 * 60;
        let mut fresh = State::default();
        let mut old = State::default();
        for _ in 0..10 {
            fresh.typo.apply_accept(NOW, TypoKind::Fuzzy, "si", "shi");
            old.typo
                .apply_accept(NOW - 30 * day, TypoKind::Fuzzy, "si", "shi");
        }
        let fresh_pen = TypoReader {
            state: Some(&fresh.typo),
            now: NOW,
        }
        .penalty(TypoKind::Fuzzy, "si", "shi", true)
        .unwrap();
        let old_pen = TypoReader {
            state: Some(&old.typo),
            now: NOW,
        }
        .penalty(TypoKind::Fuzzy, "si", "shi", true)
        .unwrap();
        assert!(
            old_pen > fresh_pen,
            "30 天后折扣应衰减：{old_pen} vs {fresh_pen}"
        );
        assert!(old_pen < crate::fuzzy::FUZZY_PENALTY + 1e-5);
    }

    #[test]
    fn single_syllable_blocks_discount_but_not_reject_surcharge() {
        let mut st = State::default();
        for _ in 0..50 {
            st.typo.apply_accept(NOW, TypoKind::Fuzzy, "si", "shi");
        }
        let reader = TypoReader {
            state: Some(&st.typo),
            now: NOW,
        };
        assert!(
            (reader.penalty(TypoKind::Fuzzy, "si", "shi", false).unwrap()
                - crate::fuzzy::FUZZY_PENALTY)
                .abs()
                < 1e-5
        );

        let mut rej = State::default();
        rej.typo.apply_reject(NOW, TypoKind::Fuzzy, "si", "shi");
        let reader = TypoReader {
            state: Some(&rej.typo),
            now: NOW,
        };
        assert!(
            reader.penalty(TypoKind::Fuzzy, "si", "shi", false).unwrap()
                > crate::fuzzy::FUZZY_PENALTY
        );
    }

    #[test]
    fn typo_suppression_ttl_and_persistence() {
        let day = 24 * 60 * 60;
        let mut st = State::default();
        assert!(st.typo.apply_suppress(NOW - 89 * day, "shabg"));
        assert!(st.typo.is_suppressed("shabg", NOW));
        assert!(st.typo.apply_unsuppress("shabg"));
        assert!(!st.typo.is_suppressed("shabg", NOW));

        let mut old = State::default();
        assert!(old.typo.apply_suppress(NOW - 91 * day, "shabg"));
        assert!(!old.typo.is_suppressed("shabg", NOW));

        let mut twice = State::default();
        assert!(twice.typo.apply_suppress(NOW - 200 * day, "shabg"));
        assert!(twice.typo.apply_suppress(NOW - 200 * day, "shabg"));
        assert!(twice.typo.is_suppressed("shabg", NOW), ">=2 次抑制持久生效");
    }

    #[test]
    fn typo_snapshot_roundtrip_is_stable() {
        let mut st = State::default();
        assert!(st.typo.apply_accept(NOW, TypoKind::Fuzzy, "si", "shi"));
        assert!(st.typo.apply_reject(NOW, TypoKind::Neighbor, "hap", "hao"));
        assert!(st.typo.apply_suppress(NOW, "shabg"));
        let snap = snapshot_lines(&st);
        assert!(snap.contains("\nW\t"), "{snap}");
        assert!(snap.contains("\nZ\t"), "{snap}");
        let reparsed = replay_lines(snap.lines());
        assert_eq!(snapshot_lines(&reparsed), snap);
        let pair = reparsed
            .typo
            .pairs
            .get("si")
            .and_then(|m| m.get("shi"))
            .copied()
            .unwrap();
        assert_eq!((pair.accepted, pair.rejected), (1, 0));
        assert!(reparsed.typo.is_suppressed("shabg", NOW));
    }

    #[test]
    fn typo_capacity_evicts_old_weakest_but_keeps_new() {
        let mut st = State::default();
        for i in 0..MAX_TYPO_ENTRIES {
            let typed = format!("t{i}");
            let intended = format!("i{i}");
            st.typo.pairs.entry(typed).or_default().insert(
                intended,
                TypoStat {
                    accepted: 1,
                    rejected: 0,
                    last: i as u64,
                    kind: TypoKind::Fuzzy,
                },
            );
            st.typo.pair_count += 1;
        }
        assert!(st.typo.apply_accept(NOW, TypoKind::Fuzzy, "si", "shi"));
        assert_eq!(st.typo.pair_count, MAX_TYPO_ENTRIES);
        assert!(st
            .typo
            .pairs
            .get("si")
            .is_some_and(|m| m.contains_key("shi")));
        assert!(!st.typo.pairs.contains_key("t0"), "最旧最弱项应被淘汰");
    }

    #[test]
    fn rerank_origins_protects_literal_top() {
        let mut st = State::default();
        st.picks.insert(
            "呢号".to_string(),
            PickStat {
                count: 100,
                last: NOW,
            },
        );
        let tag = TypoTag {
            typed_start: 0,
            typed_end: 2,
            intended_idx: crate::fuzzy::syllable_index("shi").unwrap(),
            kind: TypoKind::Fuzzy,
        };
        let mut cands = vec!["你好".to_string(), "呢号".to_string()];
        let mut cost = vec![5.0, 5.2];
        let mut origins = Some(Box::new(vec![None, Some(tag)]));
        let slice = origins.as_deref_mut().map(|v| v.as_mut_slice());
        rerank_with_origins_inner(&st, "", &mut cands, &mut cost, slice, NOW);
        assert_eq!(cands[0], "你好", "字面首选不能被错拼候选借提频反超");
        assert_eq!(cands[1], "呢号");
        assert_eq!(origins.as_ref().unwrap()[0], None);
        assert_eq!(origins.as_ref().unwrap()[1], Some(tag));
        assert!(cost[1] >= cost[0] + 1e-4 - 1e-6);
    }

    #[test]
    fn key_pick_bonus_grows_decays_and_caps() {
        let day = 24 * 60 * 60;
        assert_eq!(key_pick_bonus(0, NOW, NOW), 0);
        assert_eq!(key_pick_bonus(1, NOW, NOW), 50_000);
        assert_eq!(key_pick_bonus(2, NOW, NOW), 100_000);
        assert_eq!(key_pick_bonus(10, NOW, NOW), KEY_PICK_FREQ_CAP);
        assert_eq!(key_pick_bonus(100, NOW, NOW), KEY_PICK_FREQ_CAP);
        // 14 天半衰期：2 次在 14 天后等价 1 次，28 天后等价 0.5 次。
        assert_eq!(key_pick_bonus(2, NOW - 14 * day, NOW), 50_000);
        assert_eq!(key_pick_bonus(2, NOW - 28 * day, NOW), 25_000);
        // last == 0 不衰减。
        assert_eq!(key_pick_bonus(1, 0, NOW), 50_000);
        assert_eq!(key_pick_bonus(1, NOW - 1000 * day, NOW), 0);
    }

    #[test]
    fn retype_correction_rolls_back_wrong_pick_and_skips_dirty_bigram() {
        let mut st = State::default();
        st.apply_pick(NOW, "benji", "本级");
        st.apply_pick(NOW + 4, "benji", "本机");
        assert!(!st.picks.contains_key("本级"), "误选应回滚归零并删除");
        assert!(
            !st.key_picks["benji"].contains_key("本级"),
            "按-key 误选也应回滚"
        );
        assert_eq!(st.picks["本机"].count, 1);
        assert_eq!(st.key_picks["benji"]["本机"].count, 1);
        assert!(
            st.bigrams.get("本级").is_none(),
            "改选不得建立 本级 -> 本机 脏 bigram"
        );
        assert!(st.pairs.is_empty());
        assert!(st.earlier.is_none());

        // 多次旧选后改选：只回滚 1 次并恢复之前的时间戳。
        let mut st = State::default();
        st.apply_pick(NOW, "benji", "本级");
        st.apply_pick(NOW + 100, "benji", "本级");
        assert_eq!(st.picks["本级"].count, 2);
        assert_eq!(st.key_picks["benji"]["本级"].count, 2);
        st.apply_pick(NOW + 106, "benji", "本机");
        assert_eq!(st.picks["本级"].count, 1);
        assert_eq!(st.picks["本级"].last, NOW);
        assert_eq!(st.key_picks["benji"]["本级"].count, 1);
        assert_eq!(st.key_picks["benji"]["本级"].last, NOW);
        assert_eq!(st.picks["本机"].count, 1);

        // 超过 15s 的同键改选不回滚。
        let mut st = State::default();
        st.apply_pick(NOW, "benji", "本级");
        st.apply_pick(NOW + 16, "benji", "本机");
        assert_eq!(st.picks["本级"].count, 1);
        assert_eq!(st.key_picks["benji"]["本级"].count, 1);
        assert_eq!(st.picks["本机"].count, 1);
    }

    #[test]
    fn snapshot_roundtrip_preserves_key_picks() {
        let mut st = State::default();
        st.apply_pick(NOW, "benji", "本机");
        st.apply_pick(NOW + 20, "benji", "本机");
        st.apply_pick(NOW + 40, "feishu", "飞书");
        let snap = snapshot_lines(&st);
        assert!(snap.contains("\nK\t"), "{snap}");
        assert!(
            snap.contains(&format!("K\t{}\t2\tbenji\t本机\n", NOW + 20)),
            "{snap}"
        );
        assert!(
            snap.contains(&format!("K\t{}\t1\tfeishu\t飞书\n", NOW + 40)),
            "{snap}"
        );
        let reparsed = replay_lines(snap.lines());
        assert_eq!(snapshot_lines(&reparsed), snap);
        assert_eq!(reparsed.key_picks["benji"]["本机"].count, 2);
        assert_eq!(reparsed.key_picks["benji"]["本机"].last, NOW + 20);
        assert_eq!(reparsed.key_picks["feishu"]["飞书"].count, 1);
    }

    struct ResetLearning;
    impl Drop for ResetLearning {
        fn drop(&mut self) {
            if let Some(store) = STORE.get() {
                if let Ok(mut g) = store.write() {
                    *g = State::default();
                }
            }
            HAS_KEY_PICKS.store(false, Ordering::Relaxed);
            HAS_TYPO_STATE.store(false, Ordering::Relaxed);
        }
    }

    fn engine_for(input: &str) -> crate::engine::Engine {
        let mut e = crate::engine::Engine::new();
        for ch in input.chars() {
            e.push_char(ch);
        }
        e
    }

    #[test]
    fn key_pick_promotes_homophone_in_engine_and_sentence() {
        crate::dict::init();
        // 基线：没有学习态时模糊路径对 zongguo -> 中国 的代价。
        let baseline_cost = {
            let e = engine_for("zongguo");
            e.cands
                .iter()
                .position(|c| c == "中国")
                .map(|i| e.cost[i])
        };
        let mut base_hits = Vec::new();
        crate::dict::exact_into_static(
            "zhongguo",
            6,
            crate::zh::Variant::Hans,
            &mut base_hits,
        );
        let base_zhongguo = *base_hits
            .iter()
            .find(|h| h.val == "中国")
            .expect("内置词库应包含 zhongguo -> 中国");
        assert_ne!(base_zhongguo.val_id, u32::MAX);

        let t = now();
        let mut st = State::default();
        st.apply_pick(t - 20, "benji", "本机");
        st.apply_pick(t, "benji", "本机");
        // 人为构造高按-key 权重：模糊/错拼路径不得吃到这份加成。
        st.key_picks.insert(
            "zhongguo".to_string(),
            HashMap::from([(
                "中国".to_string(),
                PickStat {
                    count: 10,
                    last: t,
                },
            )]),
        );
        let store = STORE.get_or_init(|| RwLock::new(State::default()));
        *store.write().unwrap_or_else(|e| e.into_inner()) = st;
        HAS_KEY_PICKS.store(true, Ordering::Relaxed);
        let _reset = ResetLearning;

        // 字面路径吃加成且保留内置 val_id；静态/模糊路径不吃加成。
        let mut lit_hits = Vec::new();
        crate::dict::exact_into("zhongguo", 6, crate::zh::Variant::Hans, &mut lit_hits);
        let lit_zhongguo = lit_hits.iter().find(|h| h.val == "中国").unwrap();
        assert!(lit_zhongguo.freq > base_zhongguo.freq);
        assert_eq!(lit_zhongguo.val_id, base_zhongguo.val_id);
        let mut static_hits = Vec::new();
        crate::dict::exact_into_static(
            "zhongguo",
            6,
            crate::zh::Variant::Hans,
            &mut static_hits,
        );
        let static_zhongguo = static_hits.iter().find(|h| h.val == "中国").unwrap();
        assert_eq!(
            static_zhongguo.freq, base_zhongguo.freq,
            "exact_into_static 不得叠加按-key 动态词频"
        );
        let after_cost = {
            let e = engine_for("zongguo");
            e.cands
                .iter()
                .position(|c| c == "中国")
                .map(|i| e.cost[i])
        };
        match (baseline_cost, after_cost) {
            (Some(a), Some(b)) => assert!(
                (a - b).abs() < 1e-6,
                "模糊音路径不得吃按-key 加成：{a} vs {b}"
            ),
            (None, None) => {}
            other => panic!("模糊路径候选集合异常: {other:?}"),
        }

        // 选中 benji -> 本机 两次后应立即登顶，并带动长句词图解码。
        let benji = engine_for("benji");
        assert_eq!(benji.cands[0], "本机");
        let sentence = engine_for("benjidizhi");
        assert_eq!(sentence.cands[0], "本机地址");
    }

    #[test]
    fn rerank_key_boost_only_skips_picks_for_exact_dict_entries() {
        crate::dict::init();
        assert!(!crate::dict::contains_exact("womenyihui", "我们也会"));
        assert!(crate::dict::contains_exact("benji", "本机"));

        // 多词整句不在 exact_into 的单条目产物中：即便 key_picks 有记录，
        // 仍应保留全局 picks 重排提升。
        let mut st = State::default();
        st.picks.insert(
            "我们也会".into(),
            PickStat {
                count: 4,
                last: NOW,
            },
        );
        st.key_picks.insert(
            "womenyihui".into(),
            HashMap::from([(
                "我们也会".into(),
                PickStat {
                    count: 4,
                    last: NOW,
                },
            )]),
        );
        let mut cands = vec!["我们一会".into(), "我们也会".into()];
        let mut cost = vec![5.0, 5.1];
        rerank_with_origins_inner(
            &st,
            "womenyihui",
            &mut cands,
            &mut cost,
            None,
            NOW,
        );
        assert_eq!(cands[0], "我们也会", "多词整句应保留全局 picks 重排");
        let expected = 5.1_f32 - boost_of(4, NOW, NOW);
        assert!((cost[0] - expected).abs() < 1e-5, "cost={:?}", cost);

        // 精确单词典词已由 exact_into 按-key 加频，此处不得重复叠加 picks 减免。
        let mut st = State::default();
        st.picks.insert(
            "本机".into(),
            PickStat {
                count: 100,
                last: NOW,
            },
        );
        st.key_picks.insert(
            "benji".into(),
            HashMap::from([(
                "本机".into(),
                PickStat {
                    count: 2,
                    last: NOW,
                },
            )]),
        );
        let mut cands = vec!["本级".into(), "本机".into()];
        let mut cost = vec![5.0, 5.1];
        rerank_with_origins_inner(&st, "benji", &mut cands, &mut cost, None, NOW);
        assert_eq!(cands[0], "本级", "精确词不得重复计分反超");
        assert!((cost[0] - 5.0).abs() < 1e-6, "cost={:?}", cost);
        assert!((cost[1] - 5.1).abs() < 1e-6, "cost={:?}", cost);
    }
}
