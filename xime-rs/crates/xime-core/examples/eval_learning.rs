//! 学习日志评估器：静态对比（空基线 vs 指定日志）与在线学习曲线。
//!
//! 用法见 `--help`。所有实验都在临时 `XDG_STATE_HOME` 里进行，不读写宿主真实的
//! `~/.local/state/xime/learning.tsv`；`--now` 可固定内部时钟，便于重复测半衰期与
//! 10 秒上下文窗口。

use std::collections::HashSet;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use xime_core::dict;
use xime_core::engine::Engine;
use xime_core::learning;
use xime_core::session;
use xime_core::zh::Variant;

fn usage() -> ! {
    eprintln!(
        "\
eval_learning — xime 学习日志效果评估

用法:
  eval_learning --mode static --corpus FILE --journal FILE [--now EPOCH]
  eval_learning --mode online --stream FILE [--now EPOCH]

语料格式（TSV，忽略空行与 # 注释）:
  static: pinyin<TAB>target
  online: dt_seconds<TAB>pinyin<TAB>target
    dt_seconds 是距上一次选词的秒数；首行同样累加到基准时钟上。

选项:
  --mode MODE      static: 同进程对比空基线 vs 指定 learning.tsv
                   online: 按 stream 顺序模拟「查询 -> 选中 -> 记录」在线学习
  --corpus FILE    static 语料
  --journal FILE   static 要对比的 learning.tsv（只读复制到临时目录）
  --stream FILE    online 事件流
  --now EPOCH      固定内部时钟（Unix 秒），默认当前时间
  -h, --help       显示本帮助

输出:
  static: Top-1/Top-5/MRR、重排改善/退化、Top-1 受损样例、重放与解码 P50/P95
  online: 全部/首次/重复事件的 Top-1/Top-5/MRR、平均排名、选词写入 P50/P95
"
    );
    process::exit(0);
}

fn die(msg: impl AsRef<str>) -> ! {
    eprintln!("eval_learning: {}", msg.as_ref());
    process::exit(2);
}

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> TempDir {
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = env::temp_dir().join(format!("xime-eval-{}-{}-{}", tag, process::id(), ts));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("xime")).unwrap();
        TempDir(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Args {
    mode: Option<String>,
    corpus: Option<PathBuf>,
    journal: Option<PathBuf>,
    stream: Option<PathBuf>,
    now: Option<u64>,
}

fn parse_args() -> Args {
    let mut args = Args {
        mode: None,
        corpus: None,
        journal: None,
        stream: None,
        now: None,
    };
    let argv: Vec<String> = env::args().skip(1).collect();
    let mut i = 0;
    while i < argv.len() {
        let flag = argv[i].as_str();
        let value = |i: usize, flag: &str| -> String {
            argv.get(i + 1)
                .cloned()
                .unwrap_or_else(|| die(format!("{flag} 缺少参数")))
        };
        match flag {
            "-h" | "--help" => usage(),
            "--mode" => {
                args.mode = Some(value(i, flag));
                i += 2;
            }
            "--corpus" => {
                args.corpus = Some(PathBuf::from(value(i, flag)));
                i += 2;
            }
            "--journal" => {
                args.journal = Some(PathBuf::from(value(i, flag)));
                i += 2;
            }
            "--stream" => {
                args.stream = Some(PathBuf::from(value(i, flag)));
                i += 2;
            }
            "--now" => {
                let v = value(i, flag);
                let parsed = v
                    .parse::<u64>()
                    .unwrap_or_else(|_| die(format!("--now 不是 Unix 秒: {v}")));
                args.now = Some(parsed);
                i += 2;
            }
            other => die(format!("未知参数: {other}（--help 查看用法）")),
        }
    }
    args
}

fn current_epoch() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn read_text(path: &Path) -> String {
    fs::read_to_string(path).unwrap_or_else(|e| die(format!("读取 {} 失败: {e}", path.display())))
}

fn read_corpus(path: &Path) -> Vec<(String, String)> {
    let text = read_text(path);
    let mut out = Vec::new();
    for (idx, line) in text.lines().enumerate() {
        let line = line.trim_end_matches('\r');
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut parts = line.split('\t');
        let pinyin = parts.next().unwrap_or("").trim();
        let target = parts.next().unwrap_or("").trim();
        if pinyin.is_empty() || target.is_empty() {
            die(format!(
                "{}:{} 格式应为 pinyin<TAB>target: {line:?}",
                path.display(),
                idx + 1
            ));
        }
        out.push((pinyin.to_string(), target.to_string()));
    }
    out
}

fn read_stream(path: &Path) -> Vec<(u64, String, String)> {
    let text = read_text(path);
    let mut out = Vec::new();
    for (idx, line) in text.lines().enumerate() {
        let line = line.trim_end_matches('\r');
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let parts: Vec<&str> = line.split('\t').collect();
        if parts.len() < 3 {
            die(format!(
                "{}:{} 格式应为 dt_seconds<TAB>pinyin<TAB>target: {line:?}",
                path.display(),
                idx + 1
            ));
        }
        let dt = parts[0]
            .trim()
            .parse::<u64>()
            .unwrap_or_else(|_| die(format!("{}:{} dt 不是非负整数", path.display(), idx + 1)));
        let pinyin = parts[1].trim();
        let target = parts[2].trim();
        if pinyin.is_empty() || target.is_empty() {
            die(format!(
                "{}:{} pinyin/target 不能为空",
                path.display(),
                idx + 1
            ));
        }
        out.push((dt, pinyin.to_string(), target.to_string()));
    }
    out
}

fn candidates(pinyin: &str) -> Vec<String> {
    let mut engine = Engine::new();
    engine.set_variant(Variant::Hans);
    for ch in pinyin.chars() {
        engine.push_char(ch);
    }
    engine.cands
}

fn rank_of(cands: &[String], target: &str) -> usize {
    cands
        .iter()
        .position(|cand| cand == target)
        .map(|i| i + 1)
        .unwrap_or(0)
}

#[derive(Default)]
struct RankStats {
    total: usize,
    top1: usize,
    top5: usize,
    mrr: f64,
}

impl RankStats {
    fn add(&mut self, rank: usize) {
        self.total += 1;
        if rank == 1 {
            self.top1 += 1;
        }
        if (1..=5).contains(&rank) {
            self.top5 += 1;
        }
        if rank > 0 {
            self.mrr += 1.0 / rank as f64;
        }
    }

    fn top1_pct(&self) -> f64 {
        pct(self.top1, self.total)
    }

    fn top5_pct(&self) -> f64 {
        pct(self.top5, self.total)
    }

    fn mrr(&self) -> f64 {
        if self.total == 0 {
            0.0
        } else {
            self.mrr / self.total as f64
        }
    }
}

fn pct(part: usize, total: usize) -> f64 {
    if total == 0 {
        0.0
    } else {
        part as f64 * 100.0 / total as f64
    }
}

fn percentile_ms(values: &[f64], p: f64) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let idx = ((sorted.len() - 1) as f64 * p).round() as usize;
    sorted[idx]
}

fn mean(values: &[f64]) -> f64 {
    if values.is_empty() {
        0.0
    } else {
        values.iter().sum::<f64>() / values.len() as f64
    }
}

fn run_static(corpus_path: &Path, journal_path: &Path, now: Option<u64>) {
    if !journal_path.is_file() {
        die(format!("学习日志不存在: {}", journal_path.display()));
    }
    let corpus = read_corpus(corpus_path);
    let base_now = now.unwrap_or_else(current_epoch);
    let tmp = TempDir::new("static");

    let base_state = tmp.path().join("base");
    fs::create_dir_all(base_state.join("xime")).unwrap();
    let learn_state = tmp.path().join("learn");
    fs::create_dir_all(learn_state.join("xime")).unwrap();
    fs::copy(journal_path, learn_state.join("xime").join("learning.tsv"))
        .unwrap_or_else(|e| die(format!("复制学习日志失败: {e}")));

    dict::init();
    learning::eval_set_now(Some(base_now));

    // 基线：空状态目录。
    env::set_var("XDG_STATE_HOME", &base_state);
    let t0 = Instant::now();
    let base_distinct = learning::eval_reload();
    let base_replay_ms = t0.elapsed().as_secs_f64() * 1000.0;
    // 先热身一次解码器（加载语言模型等一次性开销），不计入语料计时。
    let _ = candidates("nihao");

    let mut base_stats = RankStats::default();
    let mut base_ranks = Vec::with_capacity(corpus.len());
    let mut base_tops = Vec::with_capacity(corpus.len());
    let mut base_lat = Vec::with_capacity(corpus.len());
    for (pinyin, target) in &corpus {
        let t0 = Instant::now();
        let cands = candidates(pinyin);
        base_lat.push(t0.elapsed().as_secs_f64() * 1000.0);
        let rank = rank_of(&cands, target);
        base_stats.add(rank);
        base_ranks.push(rank);
        base_tops.push(cands.first().cloned());
    }

    // 学习后：复制进来的指定日志。
    env::set_var("XDG_STATE_HOME", &learn_state);
    let t0 = Instant::now();
    let learn_distinct = learning::eval_reload();
    let learn_replay_ms = t0.elapsed().as_secs_f64() * 1000.0;

    let mut learn_stats = RankStats::default();
    let mut learn_ranks = Vec::with_capacity(corpus.len());
    let mut learn_tops = Vec::with_capacity(corpus.len());
    let mut learn_lat = Vec::with_capacity(corpus.len());
    for (pinyin, target) in &corpus {
        let t0 = Instant::now();
        let cands = candidates(pinyin);
        learn_lat.push(t0.elapsed().as_secs_f64() * 1000.0);
        let rank = rank_of(&cands, target);
        learn_stats.add(rank);
        learn_ranks.push(rank);
        learn_tops.push(cands.first().cloned());
    }

    let mut improved = 0usize;
    let mut regressed = 0usize;
    let mut top1_gained = 0usize;
    let mut top1_damaged = 0usize;
    let mut damaged_examples = Vec::new();
    for (i, (pinyin, target)) in corpus.iter().enumerate() {
        let b = base_ranks[i];
        let l = learn_ranks[i];
        let rank_better = match (b, l) {
            (0, _) => l > 0,
            (_, 0) => false,
            _ => l < b,
        };
        let rank_worse = match (b, l) {
            (0, _) => false,
            (_, 0) => true,
            _ => l > b,
        };
        if rank_better {
            improved += 1;
        }
        if rank_worse {
            regressed += 1;
        }
        if l == 1 && b != 1 {
            top1_gained += 1;
        }
        if b == 1 && l != 1 {
            top1_damaged += 1;
            if damaged_examples.len() < 5 {
                damaged_examples.push(format!(
                    "{pinyin} target={target} learned_top1={}",
                    learn_tops[i].as_deref().unwrap_or("<无>")
                ));
            }
        }
    }

    println!("== static evaluation ==");
    println!(
        "corpus: {} queries  journal: {}  now: {}",
        corpus.len(),
        journal_path.display(),
        base_now
    );
    println!(
        "baseline: top1={}/{} ({:.1}%)  top5={}/{} ({:.1}%)  MRR={:.3}  replay={:.2}ms  decode_p50={:.3}ms  p95={:.3}ms  picks={}",
        base_stats.top1,
        base_stats.total,
        base_stats.top1_pct(),
        base_stats.top5,
        base_stats.total,
        base_stats.top5_pct(),
        base_stats.mrr(),
        base_replay_ms,
        percentile_ms(&base_lat, 0.50),
        percentile_ms(&base_lat, 0.95),
        base_distinct
    );
    println!(
        "learned : top1={}/{} ({:.1}%)  top5={}/{} ({:.1}%)  MRR={:.3}  replay={:.2}ms  decode_p50={:.3}ms  p95={:.3}ms  picks={}",
        learn_stats.top1,
        learn_stats.total,
        learn_stats.top1_pct(),
        learn_stats.top5,
        learn_stats.total,
        learn_stats.top5_pct(),
        learn_stats.mrr(),
        learn_replay_ms,
        percentile_ms(&learn_lat, 0.50),
        percentile_ms(&learn_lat, 0.95),
        learn_distinct
    );
    println!(
        "delta   : top1={:+.1}pp  top5={:+.1}pp  MRR={:+.3}  improved={}  regressed={}  top1_gained={}  top1_damaged={}",
        learn_stats.top1_pct() - base_stats.top1_pct(),
        learn_stats.top5_pct() - base_stats.top5_pct(),
        learn_stats.mrr() - base_stats.mrr(),
        improved,
        regressed,
        top1_gained,
        top1_damaged
    );
    for line in damaged_examples {
        println!("  top1_damaged: {line}");
    }
}

fn run_online(stream_path: &Path, now: Option<u64>) {
    let events = read_stream(stream_path);
    let base_now = now.unwrap_or_else(current_epoch);
    let tmp = TempDir::new("online");

    // 在线模式要模拟记录，先清掉可能从宿主继承的关闭开关，并隔离状态目录。
    env::remove_var("XIME_LEARNING");
    env::remove_var("XIME_HISTORY");
    env::set_var("XDG_STATE_HOME", tmp.path());
    learning::eval_set_now(Some(base_now));
    learning::eval_reload();
    dict::init();
    // 热身解码器，避免把一次性加载算进第一个事件或写入延迟。
    let _ = candidates("nihao");

    let mut clock = base_now;
    let mut all = RankStats::default();
    let mut first = RankStats::default();
    let mut repeat = RankStats::default();
    let mut ranks = Vec::with_capacity(events.len());
    let mut seen: HashSet<(String, String)> = HashSet::new();
    let mut misses = 0usize;
    let mut pick_lat = Vec::with_capacity(events.len());

    for (dt, pinyin, target) in &events {
        clock = clock.saturating_add(*dt);
        learning::eval_set_now(Some(clock));

        let cands = candidates(pinyin);
        let rank = rank_of(&cands, target);
        all.add(rank);
        ranks.push(rank);
        let is_first = seen.insert((pinyin.clone(), target.clone()));
        if is_first {
            first.add(rank);
        } else {
            repeat.add(rank);
        }

        if let Some(idx) = cands.iter().position(|cand| cand == target) {
            let t0 = Instant::now();
            let picked = session::pick_for(pinyin, idx, &cands);
            pick_lat.push(t0.elapsed().as_secs_f64() * 1000.0);
            assert_eq!(picked.as_deref(), Some(target.as_str()));
        } else {
            misses += 1;
        }
    }

    let rank_values: Vec<f64> = ranks
        .iter()
        .filter(|&&r| r > 0)
        .map(|&r| r as f64)
        .collect();
    let journal_lines = learning::path()
        .and_then(|p| fs::read_to_string(p).ok())
        .map(|s| s.lines().count())
        .unwrap_or(0);

    println!("== online evaluation ==");
    println!(
        "events: {}  stream: {}  now: {}  misses: {}  journal_lines: {}",
        events.len(),
        stream_path.display(),
        base_now,
        misses,
        journal_lines
    );
    println!(
        "all     : top1={}/{} ({:.1}%)  top5={}/{} ({:.1}%)  MRR={:.3}  avg_rank={:.2}",
        all.top1,
        all.total,
        all.top1_pct(),
        all.top5,
        all.total,
        all.top5_pct(),
        all.mrr(),
        mean(&rank_values)
    );
    println!(
        "first   : top1={}/{} ({:.1}%)  MRR={:.3}",
        first.top1,
        first.total,
        first.top1_pct(),
        first.mrr()
    );
    println!(
        "repeat  : top1={}/{} ({:.1}%)  MRR={:.3}",
        repeat.top1,
        repeat.total,
        repeat.top1_pct(),
        repeat.mrr()
    );
    println!(
        "pick_ms : p50={:.3}ms  p95={:.3}ms  (n={})",
        percentile_ms(&pick_lat, 0.50),
        percentile_ms(&pick_lat, 0.95),
        pick_lat.len()
    );
}

fn main() {
    let args = parse_args();
    let mode = args
        .mode
        .as_deref()
        .unwrap_or_else(|| die("缺少 --mode static|online"));
    match mode {
        "static" => {
            let corpus = args
                .corpus
                .as_deref()
                .unwrap_or_else(|| die("static 模式需要 --corpus FILE"));
            let journal = args
                .journal
                .as_deref()
                .unwrap_or_else(|| die("static 模式需要 --journal FILE"));
            run_static(corpus, journal, args.now);
        }
        "online" => {
            let stream = args
                .stream
                .as_deref()
                .unwrap_or_else(|| die("online 模式需要 --stream FILE"));
            run_online(stream, args.now);
        }
        other => die(format!("未知 --mode: {other}")),
    }
}
