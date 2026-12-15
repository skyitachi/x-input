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
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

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
}

struct State {
    /// 文本 → 选中次数/最近时间（用于候选提频，与原 history 兼容）
    picks: HashMap<String, PickStat>,
    /// 拼音键 → 用户词列表（journal 里的 U/D 以及以后从日志重建）
    user_words: HashMap<String, Vec<UserWordEntry>>,
    /// 个人 bigram：前词 → 后词 → 次数
    bigrams: HashMap<String, HashMap<String, u32>>,
    /// 个人 trigram：前前词 → 前词 → 后词 → 次数
    trigrams: HashMap<String, HashMap<String, HashMap<String, u32>>>,
    /// 连续选词对（保留在日志供后续成词/联想使用）
    pairs: HashMap<(String, String, String, String), u32>,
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
            user_words: HashMap::new(),
            bigrams: HashMap::new(),
            trigrams: HashMap::new(),
            pairs: HashMap::new(),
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
/// 进程内追加/压缩互斥；跨进程用 `learning.lock` 上的 flock。
static IO: Mutex<()> = Mutex::new(());

fn enabled() -> bool {
    *ENABLED.get_or_init(|| {
        let v = std::env::var("XIME_LEARNING")
            .or_else(|_| std::env::var("XIME_HISTORY"))
            .ok();
        !matches!(v.as_deref(), Some("0") | Some("off") | Some("false") | Some("no"))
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
        .map(|c| if c == '\t' || c == '\n' || c == '\r' { ' ' } else { c })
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
    fn apply_pick(&mut self, ts: u64, key: &str, text: &str) {
        let Some((key, text)) = normalize_pick(key, text) else { return };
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
        let stat = self.picks.entry(text.clone()).or_default();
        stat.count = stat.count.saturating_add(1);
        stat.last = stat.last.max(ts);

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
        self.last = Some(PickCtx { key, text, ts });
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
                    let weight = parts.get(4).and_then(|s| parse_u32(s)).unwrap_or(DEFAULT_USER_WEIGHT);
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
                    if count > 0 && !parts[2].is_empty() && !parts[3].is_empty() && !parts[4].is_empty() {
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

fn load_from_disk_locked() -> State {
    if let Some(p) = path() {
        if let Ok(text) = fs::read_to_string(&p) {
            return replay_lines(text.lines());
        }
        // 首次升级：从旧版 history.tsv 迁移
        if let Some(lp) = legacy_path() {
            if let Ok(text) = fs::read_to_string(&lp) {
                let st = parse_legacy_history(&text);
                if write_snapshot_atomic(&p, &snapshot_lines(&st)).is_ok() {
                    if let Some(mp) = migrated_path() {
                        let _ = fs::rename(&lp, mp);
                    }
                }
                return st;
            }
        }
    }
    State::default()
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
    match STORE.get() {
        Some(store) => {
            let mut g = store.write().unwrap_or_else(|e| e.into_inner());
            *g = st;
        }
        None => {
            let _ = STORE.set(RwLock::new(st));
        }
    }
    n
}

fn append_line_and_maybe_compact(line: &str, need_compact: bool) {
    let Some(p) = path() else { return };
    let compacted = with_lock(|| {
        if let Some(d) = p.parent() {
            let _ = fs::create_dir_all(d);
        }
        let need_header = fs::metadata(&p).map(|m| m.len() == 0).unwrap_or(true);
        let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&p) else {
            return false;
        };
        let payload = if need_header {
            format!("{JOURNAL_HEADER}\n{line}\n")
        } else {
            format!("{line}\n")
        };
        if f.write_all(payload.as_bytes()).is_err() {
            return false;
        }
        if need_compact {
            // 压缩时从磁盘重放，把另一个前端刚追加的事件也一起收进快照
            if let Ok(text) = fs::read_to_string(&p) {
                let snap = snapshot_lines(&replay_lines(text.lines()));
                if write_snapshot_atomic(&p, &snap).is_ok() {
                    return true;
                }
            }
        }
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

/// 记录一次候选选词（key 为当时的拼音串，可空）。
pub fn record_pick(key: &str, text: &str) {
    if !enabled() {
        return;
    }
    let Some(store) = STORE.get() else { return };
    let Some((key, text)) = normalize_pick(key, text) else { return };
    let ts = now();
    let need_compact = {
        let mut g = match store.write() {
            Ok(g) => g,
            Err(e) => e.into_inner(),
        };
        g.apply_pick(ts, &key, &text);
        g.events = g.events.saturating_add(1);
        g.events >= COMPACT_AT
    };
    let line = format!("P\t{ts}\t{key}\t{text}");
    append_line_and_maybe_compact(&line, need_compact);
}

/// 写入/更新一个用户词（U 事件）。返回是否实际接受了该操作。
pub fn record_user_word(key: &str, text: &str, weight: u32) -> bool {
    let key = clean_field(key);
    let text = clean_field(text);
    if !user_key_ok(&key) || text.is_empty() || text.chars().count() > MAX_WORD_CHARS {
        return false;
    }
    let ts = now();
    let line = format!("U\t{ts}\t{key}\t{text}\t{}", weight.max(1));
    if let Some(store) = STORE.get() {
        let mut g = match store.write() {
            Ok(g) => g,
            Err(e) => e.into_inner(),
        };
        g.apply_user_upsert(ts, &key, &text, weight.max(1));
    }
    append_line_and_maybe_compact(&line, false);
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
    let line = format!("D\t{ts}\t{key}\t{text}");
    append_line_and_maybe_compact(&line, false);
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

fn rerank_with(state: &State, cands: &mut Vec<String>, cost: &mut Vec<f32>, now: u64) {
    if cands.len() < 2
        || cands.len() != cost.len()
        || (state.picks.is_empty() && state.bigrams.is_empty() && state.trigrams.is_empty())
    {
        return;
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
    let mut order: Vec<(f32, usize)> = Vec::with_capacity(cands.len());
    let mut changed = false;
    for (i, c) in cands.iter().enumerate() {
        let mut b = state
            .picks
            .get(c.as_str())
            .map(|e| boost_of(e.count, e.last, now))
            .unwrap_or(0.0);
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
        order.push((cost[i] - b, i));
    }
    if !changed {
        return;
    }
    order.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    let mut old: Vec<Option<String>> = std::mem::take(cands).into_iter().map(Some).collect();
    let old_cost = std::mem::take(cost);
    cands.reserve(old.len());
    cost.reserve(old_cost.len());
    for (v, i) in order {
        if let Some(s) = old[i].take() {
            cands.push(s);
            cost.push(v);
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
    let Some(store) = STORE.get() else { return (0, 0, 0) };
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

/// 清空学习日志与内存态，成功返回 true。
pub fn clear() -> bool {
    let mut ok = true;
    with_lock(|| {
        for p in [path(), legacy_path(), migrated_path()].into_iter().flatten() {
            match fs::remove_file(&p) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => ok = false,
            }
        }
    });
    if let Some(store) = STORE.get() {
        if let Ok(mut g) = store.write() {
            *g = State::default();
        }
    }
    ok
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
        let expected_week =
            ((5.0_f32 + 1.0).log10() * BOOST_PER_LOG) + RECENT_BONUS * 0.5;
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
        assert_eq!(st.pairs.get(&("nihao".into(), "你好".into(), "shijie".into(), "世界".into())), Some(&1));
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
            reparsed.user_words.get("shijie").and_then(|l| l.first()).map(|e| e.weight),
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
        assert_eq!(st.picks.get("你好").map(|e| (e.count, e.last)), Some((2, 1_700_000_001)));
        assert_eq!(st.picks.get("世界").map(|e| (e.count, e.last)), Some((7, 1_700_000_002)));
    }

    #[test]
    fn rerank_promotes_frequent_word() {
        let mut st = State::default();
        st.picks.insert("我们".to_string(), entry(40));
        let mut cands: Vec<String> = ["他们", "我们", "你们"].iter().map(|s| s.to_string()).collect();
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
        st.picks.insert("旧".to_string(), entry_at(20, NOW - 30 * day));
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
        st.picks.insert("高频".to_string(), entry_at(100, NOW - 30 * day));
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
        st.last = Some(PickCtx { key: "wo".into(), text: "我".into(), ts: NOW });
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
        st.earlier = Some(PickCtx { key: "wo".into(), text: "我".into(), ts: NOW - 1 });
        st.last = Some(PickCtx { key: "xiang".into(), text: "想".into(), ts: NOW });
        st.add_trigram("我", "想", "去");
        let mut cands: Vec<String> = ["你", "去"].iter().map(|s| s.to_string()).collect();
        let mut cost = vec![1.0, 1.0];
        rerank_with(&st, &mut cands, &mut cost, NOW + 1);
        assert_eq!(cands[0], "去");
    }
}
