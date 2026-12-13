//! 上屏历史：记录用户真正选中的词，用于候选提频。
//!
//! 存哪：`$XDG_STATE_HOME/xime/history.tsv`（默认 `~/.local/state/xime/`）。
//! 不放 config（那是用户手写的，程序不该往里写），也不放 runtime（会话结束就没了，
//! 而「常打哪些词」必须跨会话累积）。
//!
//! 为什么用追加写而不是每次重写整表：
//! 两个前端（Wayland / DBus）是两个进程，会同时往上屏历史里写。`O_APPEND` 的
//! 单次小写入是原子的，不需要跨进程锁；而「读-改-写整表」两个进程同时做会互相
//! 吃掉对方的增量。代价是文件会一直变长，所以超过阈值时压缩一次（把内存表整体
//! 重写，行数从「上屏次数」降到「不同的词数」）。
//!
//! 文件格式有两个版本，解析时按段数区分，压缩后自然升级：
//!
//! ```text
//! 时间戳 \t 文本                 每次上屏一行（追加写）
//! 次数  \t 最近时间 \t 文本       压缩后的聚合行（一行一个词）
//! ```
//!
//! 只记文本，不记应用名、不记上下文、不记拼音——这份数据只服务于排序，
//! 多记一点都是隐私成本。`XIME_HISTORY=off` 可整体关闭记录（读取仍可用）。

use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

/// 内存里最多保留多少条不同文本
const MAX_ENTRIES: usize = 5000;
/// 文件超过多少行时压缩一次
const COMPACT_AT: usize = 20000;
/// 单条历史能削减的最大代价（log10 单位）。
///
/// 引擎里词频差一个数量级 = 1.0 代价（`word_cost = LOG_TOTAL - log10(freq+1)`），
/// 所以 0.35 最多相当于 2.2 倍的频次差：足以把常打的词往前挪几位，
/// 但压不过词库的人工提频（`extra-words.txt` 那套）。
const MAX_BOOST: f32 = 0.35;
/// 次数每翻一个数量级，boost 增加这么多
const BOOST_PER_LOG: f32 = 0.15;
/// 超过这个字数不记：多半是长句/整段误上屏，不具统计意义
const MAX_LEN: usize = 24;

#[derive(Clone, Copy, Debug)]
struct Entry {
    count: u32,
    last: u64,
}

struct Store {
    map: HashMap<String, Entry>,
    /// 本进程累计写入的行数，用于触发压缩
    written: usize,
}

static STORE: OnceLock<RwLock<Store>> = OnceLock::new();
static ENABLED: OnceLock<bool> = OnceLock::new();
/// 压缩与清空互斥。追加写不需要它（内核保证 O_APPEND 原子）。
static IO: Mutex<()> = Mutex::new(());

/// `XIME_HISTORY=off|0|false` 时不记录。默认开启。
fn enabled() -> bool {
    *ENABLED.get_or_init(|| {
        !matches!(
            std::env::var("XIME_HISTORY").as_deref(),
            Ok("0") | Ok("off") | Ok("false") | Ok("no")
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
    base_dir().map(|d| d.join("history.tsv"))
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// 解析一行，返回 (文本, 条目)。两种格式都认。
///
/// 拆出来是为了能单测：全局 `STORE` 在测试进程里是共享的，测不了增量语义。
fn parse_line(line: &str) -> Option<(String, Entry)> {
    let line = line.trim_end_matches('\r');
    if line.is_empty() {
        return None;
    }
    let mut it = line.split('\t');
    let a = it.next()?;
    let b = it.next()?;
    match it.next() {
        // 聚合行：次数 \t 最近时间 \t 文本
        Some(v) => {
            let count = a.parse::<u32>().ok()?;
            let last = b.parse::<u64>().ok()?;
            let v = v.trim();
            if v.is_empty() {
                return None;
            }
            Some((v.to_string(), Entry { count, last }))
        }
        // 追加行：时间戳 \t 文本，出现一次算一次
        None => {
            let last = a.parse::<u64>().ok()?;
            let v = b.trim();
            if v.is_empty() {
                return None;
            }
            Some((v.to_string(), Entry { count: 1, last }))
        }
    }
}

fn load() -> (HashMap<String, Entry>, usize) {
    let mut map: HashMap<String, Entry> = HashMap::new();
    let mut lines = 0usize;
    let Some(p) = path() else {
        return (map, 0);
    };
    let Ok(text) = fs::read_to_string(&p) else {
        return (map, 0);
    };
    for line in text.lines() {
        if line.is_empty() {
            continue;
        }
        lines += 1;
        let Some((k, e)) = parse_line(line) else { continue };
        match map.get_mut(&k) {
            Some(old) => {
                old.count = old.count.saturating_add(e.count);
                old.last = old.last.max(e.last);
            }
            None => {
                map.insert(k, e);
            }
        }
    }
    (map, lines)
}

/// 启动时加载历史。返回不同词的条数。
///
/// 无论 `XIME_HISTORY` 是否关闭都加载：关闭只影响「写」，`--history` 仍要能看。
pub fn init() -> usize {
    let (map, lines) = load();
    let n = map.len();
    let store = STORE.get_or_init(|| {
        RwLock::new(Store {
            map: HashMap::new(),
            written: 0,
        })
    });
    // 首次初始化才把磁盘内容装进去；重复调用只补 written 计数
    match store.write() {
        Ok(mut g) => {
            if g.map.is_empty() && !map.is_empty() {
                g.map = map;
            }
            g.written = g.written.max(lines);
        }
        Err(e) => {
            let mut g = e.into_inner();
            if g.map.is_empty() {
                g.map = map;
            }
            g.written = g.written.max(lines);
        }
    }
    if lines >= COMPACT_AT {
        compact();
    }
    n
}

/// 追加一行。抽出来是为了能在不碰全局 `STORE` / 环境变量的前提下单测。
fn append_to(p: &std::path::Path, ts: u64, text: &str) -> std::io::Result<()> {
    if let Some(d) = p.parent() {
        let _ = fs::create_dir_all(d);
    }
    let mut f = OpenOptions::new().create(true).append(true).open(p)?;
    // 文本里的 tab/换行会把行结构搞坏，替换成空格
    let clean = text.replace(['\t', '\n', '\r'], " ");
    writeln!(f, "{ts}\t{clean}")
}

/// 记一次上屏。热路径之外（一次上屏一次），失败静默——记录历史绝不该影响打字。
pub fn record(text: &str) {
    if !enabled() || text.is_empty() || text.chars().count() > MAX_LEN {
        return;
    }
    let Some(store) = STORE.get() else { return };
    let ts = now();

    let mut g = match store.write() {
        Ok(g) => g,
        Err(e) => e.into_inner(),
    };
    // 满了就淘汰最久没用的那条，保证内存不随使用时长无限增长
    if g.map.len() >= MAX_ENTRIES && !g.map.contains_key(text) {
        if let Some(k) = g
            .map
            .iter()
            .min_by_key(|(_, e)| e.last)
            .map(|(k, _)| k.clone())
        {
            g.map.remove(&k);
        }
    }
    let e = g.map.entry(text.to_string()).or_insert(Entry { count: 0, last: ts });
    e.count = e.count.saturating_add(1);
    e.last = ts;
    g.written += 1;
    let need_compact = g.written >= COMPACT_AT;
    drop(g);

    if let Some(p) = path() {
        let _ = append_to(&p, ts, text);
    }

    if need_compact {
        compact();
    }
}

/// 把内存表整体重写一份，行数回到「不同词的个数」。
fn compact() {
    let _io = match IO.lock() {
        Ok(g) => g,
        Err(e) => e.into_inner(),
    };
    let Some(store) = STORE.get() else { return };
    let snapshot: Vec<(String, Entry)> = {
        let g = match store.read() {
            Ok(g) => g,
            Err(e) => e.into_inner(),
        };
        g.map.iter().map(|(k, v)| (k.clone(), *v)).collect()
    };
    let Some(p) = path() else { return };
    if let Some(d) = p.parent() {
        let _ = fs::create_dir_all(d);
    }
    let tmp = p.with_extension("tmp");
    let mut buf = String::with_capacity(8 * 1024);
    for (k, e) in &snapshot {
        buf.push_str(&format!("{}\t{}\t{}\n", e.count, e.last, k));
    }
    // 先写临时文件再 rename：另一个进程正在 append 时，rename 要么看到旧文件、
    // 要么看到新文件，不会看到写了一半的内容。
    if fs::write(&tmp, &buf).is_ok() && fs::rename(&tmp, &p).is_ok() {
        if let Ok(mut g) = store.write() {
            g.written = snapshot.len();
        }
    }
}

/// 次数换算成代价削减量。没有记录返回 0。
fn boost_of(count: u32) -> f32 {
    if count == 0 {
        return 0.0;
    }
    (((count as f32) + 1.0).log10() * BOOST_PER_LOG).min(MAX_BOOST)
}

/// 纯函数版本，便于单测：按历史重排候选。
fn rerank_with(map: &HashMap<String, Entry>, cands: &mut Vec<String>, cost: &mut Vec<f32>) {
    if cands.len() < 2 || cands.len() != cost.len() || map.is_empty() {
        return;
    }
    let mut order: Vec<(f32, usize)> = Vec::with_capacity(cands.len());
    let mut changed = false;
    for (i, c) in cands.iter().enumerate() {
        let b = match map.get(c.as_str()) {
            Some(e) => boost_of(e.count),
            None => 0.0,
        };
        if b > 0.0 {
            changed = true;
        }
        order.push((cost[i] - b, i));
    }
    if !changed {
        return;
    }
    // sort_by 是稳定排序：加成相同、代价也相同的候选保持原有先后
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

/// 候选产出后调用：把常上屏的词往前挪一点。
///
/// 必须在 emoji 插入之前调用——emoji 的代价是 1e6 的哨兵值，不参与这套排序。
pub fn rerank(cands: &mut Vec<String>, cost: &mut Vec<f32>) {
    if cands.len() < 2 {
        return;
    }
    let Some(store) = STORE.get() else { return };
    let g = match store.read() {
        Ok(g) => g,
        Err(e) => e.into_inner(),
    };
    if g.map.is_empty() {
        return;
    }
    // 借用冲突：rerank_with 要 &HashMap，map 在锁里。直接传引用即可，
    // 锁的 guard 活着就不会被改。
    rerank_with(&g.map, cands, cost);
}

/// 次数最高的 n 条，供 `xime --history` 查看。返回 (文本, 次数, 最近时间)。
pub fn top(n: usize) -> Vec<(String, u32, u64)> {
    let Some(store) = STORE.get() else {
        let (map, _) = load();
        let mut v: Vec<(String, u32, u64)> = map
            .into_iter()
            .map(|(k, e)| (k, e.count, e.last))
            .collect();
        v.sort_by(|a, b| b.1.cmp(&a.1).then(b.2.cmp(&a.2)));
        v.truncate(n);
        return v;
    };
    let g = match store.read() {
        Ok(g) => g,
        Err(e) => e.into_inner(),
    };
    let mut v: Vec<(String, u32, u64)> = g
        .map
        .iter()
        .map(|(k, e)| (k.clone(), e.count, e.last))
        .collect();
    v.sort_by(|a, b| b.1.cmp(&a.1).then(b.2.cmp(&a.2)));
    v.truncate(n);
    v
}

/// 清空历史，返回是否成功。
pub fn clear() -> bool {
    let _io = match IO.lock() {
        Ok(g) => g,
        Err(e) => e.into_inner(),
    };
    if let Some(store) = STORE.get() {
        if let Ok(mut g) = store.write() {
            g.map.clear();
            g.written = 0;
        }
    }
    match path() {
        Some(p) => match fs::remove_file(&p) {
            Ok(()) => true,
            Err(e) => e.kind() == std::io::ErrorKind::NotFound,
        },
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(count: u32) -> Entry {
        Entry { count, last: 0 }
    }

    #[test]
    fn append_line_is_reparseable() {
        let p = std::env::temp_dir().join(format!("xime-append-{}.tsv", std::process::id()));
        let _ = fs::remove_file(&p);

        append_to(&p, 1_700_000_000, "测试\t词").unwrap();
        append_to(&p, 1_700_000_001, "第二行").unwrap();

        let s = fs::read_to_string(&p).unwrap();
        let lines: Vec<&str> = s.lines().collect();
        assert_eq!(lines.len(), 2, "两次追加应该是两行");

        // 文本里的 tab 必须是空格：否则一行会被解析成四段，整条记录作废
        let (k, e) = parse_line(lines[0]).unwrap();
        assert_eq!(k, "测试 词");
        assert_eq!(e.count, 1);
        assert_eq!(e.last, 1_700_000_000);

        let (k, _) = parse_line(lines[1]).unwrap();
        assert_eq!(k, "第二行");

        let _ = fs::remove_file(&p);
    }

    #[test]
    fn boost_grows_with_count_but_is_capped() {
        assert_eq!(boost_of(0), 0.0);
        assert!(boost_of(1) > 0.0);
        assert!(boost_of(10) > boost_of(1));
        assert!(boost_of(100) > boost_of(10));
        // 上限：无论打多少次都不会越过 MAX_BOOST
        assert!(boost_of(1_000_000) <= MAX_BOOST);
        assert!((boost_of(1_000_000) - MAX_BOOST).abs() < 1e-6);
    }

    #[test]
    fn parses_both_line_formats() {
        let (k, e) = parse_line("1700000000\t你好").unwrap();
        assert_eq!(k, "你好");
        assert_eq!(e.count, 1);
        assert_eq!(e.last, 1_700_000_000);

        let (k, e) = parse_line("7\t1700000001\t世界").unwrap();
        assert_eq!(k, "世界");
        assert_eq!(e.count, 7);
        assert_eq!(e.last, 1_700_000_001);

        assert!(parse_line("").is_none());
        assert!(parse_line("垃圾行").is_none());
        assert!(parse_line("123\t").is_none());
    }

    #[test]
    fn rerank_promotes_frequent_word() {
        let mut map = HashMap::new();
        // 40 次上屏，boost ≈ 0.24
        map.insert("我们".to_string(), entry(40));
        let mut cands: Vec<String> = ["他们", "我们", "你们"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        // 原来「我们」代价略高，排第二
        let mut cost = vec![1.00, 1.10, 1.20];
        rerank_with(&map, &mut cands, &mut cost);
        assert_eq!(cands[0], "我们", "常打的词应该被提到第一");
        assert!(cost[0] < cost[1]);
    }

    #[test]
    fn rerank_keeps_order_without_history() {
        let map: HashMap<String, Entry> = HashMap::new();
        let mut cands: Vec<String> = ["甲", "乙", "丙"].iter().map(|s| s.to_string()).collect();
        let mut cost = vec![1.0, 2.0, 3.0];
        rerank_with(&map, &mut cands, &mut cost);
        assert_eq!(cands, ["甲", "乙", "丙"]);
        assert_eq!(cost, [1.0, 2.0, 3.0]);
    }

    #[test]
    fn rerank_does_not_resurrect_weak_candidates() {
        let mut map = HashMap::new();
        map.insert("乙".to_string(), entry(2)); // boost ≈ 0.07
        let mut cands: Vec<String> = ["甲", "乙", "丙"].iter().map(|s| s.to_string()).collect();
        // 「乙」代价比「甲」高很多，微弱的历史加成不该翻掉它
        let mut cost = vec![1.0, 5.0, 6.0];
        rerank_with(&map, &mut cands, &mut cost);
        assert_eq!(cands[0], "甲");
    }

    #[test]
    fn rerank_is_stable_on_ties() {
        let mut map = HashMap::new();
        map.insert("乙".to_string(), entry(40));
        map.insert("丙".to_string(), entry(40));
        let mut cands: Vec<String> = ["甲", "乙", "丙"].iter().map(|s| s.to_string()).collect();
        // 乙丙同分（原顺序乙在前），甲代价低但不该被挤掉
        let mut cost = vec![0.5, 1.0, 1.0];
        rerank_with(&map, &mut cands, &mut cost);
        assert_eq!(cands[0], "甲");
        assert_eq!(cands[1], "乙");
        assert_eq!(cands[2], "丙");
    }
}
