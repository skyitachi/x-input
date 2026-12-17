//! 学习日志端到端测试：迁移、压缩、多进程并发写、关闭记录与密码框透传。
//!
//! `learning` 里有进程级 `OnceLock` 状态与只读一次的环境变量缓存，所以每个场景
//! 都在独立子进程里跑（复用当前测试二进制并指定 `--exact e2e_worker`），避免
//! 用例之间串状态；夹具目录通过 `XDG_STATE_HOME` 隔离，不触碰宿主真实数据。

use std::collections::HashSet;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

use xime_core::engine::Engine;
use xime_core::learning;
use xime_core::session::{self, CtxInner, Global, KS_SPACE};
use xime_core::zh::Variant;

static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> TempDir {
        let n = NEXT_DIR.fetch_add(1, Ordering::SeqCst);
        let dir = env::temp_dir().join(format!(
            "xime-learning-e2e-{}-{}-{}",
            std::process::id(),
            tag,
            n
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("xime")).unwrap();
        TempDir(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }

    fn journal(&self) -> PathBuf {
        self.0.join("xime").join("learning.tsv")
    }

    fn legacy(&self) -> PathBuf {
        self.0.join("xime").join("history.tsv")
    }

    fn migrated(&self) -> PathBuf {
        self.0.join("xime").join("history.tsv.migrated")
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn worker_command(state_dir: &Path, case: &str, envs: &[(&str, &str)]) -> Command {
    let exe = env::current_exe().expect("current_exe");
    let mut cmd = Command::new(exe);
    cmd.arg("--exact")
        .arg("e2e_worker")
        .arg("--nocapture")
        .env_remove("XIME_LEARNING")
        .env_remove("XIME_HISTORY")
        .env_remove("XIME_TYPO_LEARNING")
        .env("XDG_STATE_HOME", state_dir)
        .env("XIME_E2E_CASE", case);
    for (k, v) in envs {
        cmd.env(k, v);
    }
    cmd
}

fn run_worker(state_dir: &Path, case: &str, envs: &[(&str, &str)], ctx: &str) -> Output {
    let out = worker_command(state_dir, case, envs)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .unwrap_or_else(|e| panic!("{ctx}: 启动子进程失败: {e}"));
    assert_worker_ok(out, ctx)
}

fn assert_worker_ok(out: Output, ctx: &str) -> Output {
    if !out.status.success() {
        panic!(
            "{ctx}: 子进程失败（status={}）\n--- stdout ---\n{}\n--- stderr ---\n{}",
            out.status,
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
    out
}

fn wait_worker(child: Child, ctx: &str) {
    let out = child
        .wait_with_output()
        .unwrap_or_else(|e| panic!("{ctx}: 等待子进程失败: {e}"));
    assert_worker_ok(out, ctx);
}

/// 子进程入口：仅在带 `XIME_E2E_CASE` 环境变量时执行对应场景。
#[test]
fn e2e_worker() {
    let Ok(case) = env::var("XIME_E2E_CASE") else {
        return;
    };
    match case.as_str() {
        "init" => worker_init(),
        "append" => worker_append(),
        "compact" => worker_compact(),
        "verify_compact" => worker_verify_compact(),
        "off" => worker_off(),
        "sensitive" => worker_sensitive(),
        "typo_accept" => worker_typo_accept(),
        "typo_reject" => worker_typo_reject(),
        "typo_suppress" => worker_typo_suppress(),
        "typo_suppress_twice" => worker_typo_suppress_twice(),
        "typo_verify_pairs" => worker_typo_verify_pairs(),
        "typo_off" => worker_typo_off(),
        "typo_shadow" => worker_typo_shadow(),
        "user_word_promotes_builtin" => worker_user_word_promotes_builtin(),
        "continuous_and_retype" => worker_continuous_and_retype(),
        "verify_continuous" => worker_verify_continuous(),
        "reload_external" => worker_reload_external(),
        other => panic!("未知 e2e case: {other}"),
    }
}

fn engine_for(input: &str) -> Engine {
    let mut engine = Engine::new();
    for ch in input.chars() {
        engine.push_char(ch);
    }
    engine
}

fn worker_init() {
    let loaded = learning::init();
    assert_eq!(loaded, 2, "迁移后应有 2 个不同选词");
    let top = learning::top(usize::MAX);
    let get = |word: &str| {
        top.iter()
            .find(|(text, _, _)| text == word)
            .map(|(_, count, last)| (*count, *last))
    };
    assert_eq!(get("你好"), Some((2, 1_700_000_002)));
    assert_eq!(get("世界"), Some((7, 1_700_000_001)));
    assert!(learning::path().unwrap().is_file());
}

fn worker_append() {
    let id: u32 = env::var("XIME_E2E_WORKER_ID")
        .expect("缺少 XIME_E2E_WORKER_ID")
        .parse()
        .expect("XIME_E2E_WORKER_ID 不是数字");
    learning::init();
    for i in 0..50 {
        learning::record_pick("nihao", &format!("词{id}_{i}"));
    }
}

fn worker_compact() {
    learning::init();
    for _ in 0..4 {
        learning::record_pick("nihao", "呢号");
    }
}

fn worker_verify_compact() {
    let loaded = learning::init();
    assert_eq!(loaded, 101, "压缩快照应保留 100 个种子词 + 呢号");
    let top = learning::top(usize::MAX);
    assert_eq!(
        top.iter()
            .find(|(word, _, _)| word == "呢号")
            .map(|(_, count, _)| *count),
        Some(4)
    );
    let seeded_total: u32 = top
        .iter()
        .filter(|(word, _, _)| word.starts_with('词'))
        .map(|(_, count, _)| *count)
        .sum();
    assert_eq!(seeded_total, 19_996);
}

fn worker_off() {
    let loaded = learning::init();
    assert_eq!(loaded, 1);
    // 关闭自动记录后，选词不该落盘，但已有日志仍可读、手动用户词仍可用。
    learning::record_pick("nihao", "你好");
    assert!(learning::record_user_word("ceshi", "测试", 123_456));
    let top = learning::top(usize::MAX);
    assert_eq!(
        top.iter()
            .find(|(word, _, _)| word == "呢号")
            .map(|(_, count, _)| *count),
        Some(500)
    );
    assert!(top.iter().all(|(word, _, _)| word != "你好"));
    assert_eq!(learning::summary().0, 1);
}

fn worker_sensitive() {
    learning::init();
    let global = Global::with_initial(true, Variant::Hans, false, "e2e");
    let mut ctx = CtxInner::new(Variant::Hans);
    ctx.sensitive = true;
    for ch in "nihao".chars() {
        let out = session::handle_key(&global, &mut ctx, ch as u32, 0, false);
        assert!(!out.consumed, "密码框按键必须透传");
        assert!(out.commit.is_none());
    }
    let out = session::handle_key(&global, &mut ctx, KS_SPACE, 0, false);
    assert!(!out.consumed && out.commit.is_none());
    assert!(!ctx.engine.active());
    assert!(learning::top(usize::MAX).is_empty());
    assert_eq!(learning::summary(), (0, 0, 0));
    assert!(
        !learning::path().expect("path").exists(),
        "密码框输入不应创建 learning.tsv"
    );

    // 对照组：同一个上下文退出密码框后正常上屏，必须留下一条学习记录。
    ctx.sensitive = false;
    for ch in "nihao".chars() {
        session::handle_key(&global, &mut ctx, ch as u32, 0, false);
    }
    let out = session::handle_key(&global, &mut ctx, KS_SPACE, 0, false);
    assert_eq!(out.commit.as_deref(), Some("你好"));
    let top = learning::top(usize::MAX);
    assert!(
        top.iter()
            .any(|(word, count, _)| word == "你好" && *count == 1),
        "普通上下文应记录选词: {top:?}"
    );
}

fn worker_typo_accept() {
    learning::init();
    let engine = engine_for("nihap");
    assert!(engine.has_typo_candidate(), "nihap 应产出纠错候选");
    let idx = (0..engine.cands.len())
        .find(|&i| engine.origin(i).is_some())
        .expect("应找到纠错候选");
    let repaired = engine.repaired_key(idx).into_owned();
    let picked = session::pick_engine(&engine, idx).expect("能选中纠错候选");
    assert_eq!(picked, engine.cands[idx]);
    assert_eq!(repaired, "nihao", "nihap 修复后的规范拼音应为 nihao");
    assert_eq!(learning::typo_summary().0, 1);
    let top = learning::top(usize::MAX);
    assert!(
        top.iter()
            .any(|(word, count, _)| word == &picked && *count == 1),
        "选词也应写入 P: {top:?}"
    );
    let journal = fs::read_to_string(learning::path().unwrap()).unwrap();
    let p_line = journal
        .lines()
        .find(|line| line.starts_with("P\t"))
        .expect("应有 P 行");
    let parts: Vec<&str> = p_line.split('\t').collect();
    assert_eq!(parts[2], repaired, "P 应记录修复后的规范拼音: {p_line}");
    assert_ne!(parts[2], "nihap");
    assert!(journal.lines().any(|line| line.starts_with("Y\t")));
}

fn worker_typo_reject() {
    learning::init();
    let engine = engine_for("sijian");
    assert!(engine.origin(0).is_some(), "sijian 首位应是模糊音候选");
    let idx = (1..engine.cands.len())
        .find(|&i| engine.origin(i).is_none())
        .expect("应能找到字面候选");
    let picked = session::pick_engine(&engine, idx).expect("能选中字面候选");
    assert_eq!(picked, engine.cands[idx]);
    assert_eq!(learning::typo_summary().0, 1);
    let top = learning::top(usize::MAX);
    assert!(top.iter().any(|(word, _, _)| word == &picked));
    let journal = fs::read_to_string(learning::path().unwrap()).unwrap();
    let p_line = journal
        .lines()
        .find(|line| line.starts_with("P\t"))
        .expect("应有 P 行");
    let parts: Vec<&str> = p_line.split('\t').collect();
    assert_eq!(parts[2], "sijian", "选字面候选时 P 保留原输入");
    assert!(journal.lines().any(|line| line.starts_with("N\t")));
    assert!(!journal.lines().any(|line| line.starts_with("Y\t")));
}

fn worker_typo_suppress() {
    learning::init();
    let engine = engine_for("shabg");
    assert!(engine.has_typo_candidate());
    let text = session::raw_commit_engine(&engine);
    assert_eq!(text, "shabg");
    assert_eq!(learning::typo_summary().1, 1);
    let again = engine_for("shabg");
    assert!(
        !again.has_typo_candidate(),
        "原样上屏抑制后不应再注入纠错边"
    );
    let journal = fs::read_to_string(learning::path().unwrap()).unwrap();
    assert!(journal.lines().any(|line| line.starts_with("S\t")));
    assert!(!journal.lines().any(|line| line.starts_with("P\t")));
}

fn worker_typo_suppress_twice() {
    learning::init();
    let first = engine_for("shabg");
    assert!(first.has_typo_candidate(), "首次输入应有纠错候选");
    assert_eq!(session::raw_commit_engine(&first), "shabg");

    let second = engine_for("shabg");
    assert!(
        !second.has_typo_candidate(),
        "第一次原样提交后纠错候选应被抑制"
    );
    assert_eq!(session::raw_commit_engine(&second), "shabg");

    let journal = fs::read_to_string(learning::path().unwrap()).unwrap();
    let s_lines = journal
        .lines()
        .filter(|line| line.starts_with("S\t"))
        .count();
    assert_eq!(
        s_lines, 2,
        "第二次原样提交也应写 S 以累计抑制次数: {journal}"
    );

    // 两次原样提交后即使过了单次 TTL（90 天），重放日志仍应保持抑制。
    let base = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    learning::eval_set_now(Some(base + 200 * 86_400));
    learning::eval_reload();
    assert!(
        learning::is_typo_suppressed("shabg"),
        "≥2 次原样提交应在 200 天后仍保持抑制"
    );
    assert!(
        !engine_for("shabg").has_typo_candidate(),
        "重放后 shabg 不应再产生纠错候选"
    );
    // 未抑制的邻近输入不受影响
    assert!(
        engine_for("lanfang").has_typo_candidate(),
        "其他输入仍应正常产生纠错候选"
    );
}

fn worker_typo_verify_pairs() {
    let loaded = learning::init();
    assert_eq!(loaded, 1);
    assert_eq!(learning::typo_summary().0, 1);
}

fn worker_typo_off() {
    learning::init();
    let engine = engine_for("nihap");
    let idx = (0..engine.cands.len())
        .find(|&i| engine.origin(i).is_some())
        .expect("应找到纠错候选");
    assert!(session::pick_engine(&engine, idx).is_some());
    let suppress = engine_for("shabg");
    assert!(suppress.has_typo_candidate());
    let _ = session::raw_commit_engine(&suppress);
    assert_eq!(learning::typo_summary(), (0, 0));
    let journal = fs::read_to_string(learning::path().unwrap()).unwrap();
    assert!(journal.lines().any(|line| line.starts_with("P\t")));
    assert!(journal.lines().all(|line| {
        !line.starts_with("Y\t") && !line.starts_with("N\t") && !line.starts_with("S\t")
    }));
}

fn worker_typo_shadow() {
    learning::init();
    let engine = engine_for("shabg");
    assert!(engine.has_typo_candidate());
    let _ = session::raw_commit_engine(&engine);
    assert_eq!(learning::typo_summary().1, 1);
    let again = engine_for("shabg");
    assert!(again.has_typo_candidate(), "影子模式只记账，不应让抑制生效");
    let journal = fs::read_to_string(learning::path().unwrap()).unwrap();
    assert!(journal.lines().any(|line| line.starts_with("S\t")));
}

fn worker_user_word_promotes_builtin() {
    learning::init();
    let before = engine_for("benji");
    assert_ne!(before.cands[0], "本机", "初始本机不应排第一");
    assert!(
        before.cands.iter().take(6).any(|c| c == "本机"),
        "本机应原本就在内置词库前 6 名: {:?}",
        before.cands
    );
    assert!(learning::record_user_word(
        "benji",
        "本机",
        learning::DEFAULT_USER_WEIGHT
    ));
    let after = engine_for("benji");
    assert_eq!(after.cands[0], "本机", "用户词应把内置词顶到第一");
}

fn worker_continuous_and_retype() {
    learning::init();
    // 短时间同键改选：先误选「本级」，随即改选「本机」。
    learning::record_pick("benji", "本级");
    learning::record_pick("benji", "本机");
    // 连续选「本机」第二次，累计 2 次。
    learning::record_pick("benji", "本机");
    let top = learning::top(usize::MAX);
    assert_eq!(
        top.iter()
            .find(|(word, _, _)| word == "本机")
            .map(|(_, count, _)| *count),
        Some(2)
    );
    assert!(
        top.iter().all(|(word, _, _)| word != "本级"),
        "误选的「本级」应被改选回滚: {top:?}"
    );
    let engine = engine_for("benji");
    assert_eq!(engine.cands[0], "本机");
}

fn worker_verify_continuous() {
    learning::init();
    let top = learning::top(usize::MAX);
    assert_eq!(
        top.iter()
            .find(|(word, _, _)| word == "本机")
            .map(|(_, count, _)| *count),
        Some(2),
        "回放后「本机」应保留 2 次"
    );
    assert!(
        top.iter().all(|(word, _, _)| word != "本级"),
        "回放同样应回滚误选的「本级」: {top:?}"
    );
    let engine = engine_for("benji");
    assert_eq!(engine.cands[0], "本机");
}

fn worker_reload_external() {
    let loaded = learning::init();
    assert_eq!(loaded, 0);
    let before = engine_for("benji");
    assert_ne!(before.cands[0], "本机");
    // 模拟外部 CLI 改写 learning.tsv。
    let path = learning::path().expect("learning path");
    fs::write(
        &path,
        "# xime-learning v1\nU\t1700000000\tbenji\t本机\t1000000\n",
    )
    .unwrap();
    assert!(learning::maybe_reload(), "外部修改后应热重载");
    let after = engine_for("benji");
    assert_eq!(after.cands[0], "本机");
}

#[test]
fn legacy_history_migrates_to_journal() {
    let tmp = TempDir::new("migration");
    let original = "\
1700000000\t你好
7\t1700000001\t世界
1700000002\t你好
";
    fs::write(tmp.legacy(), original).unwrap();

    run_worker(
        tmp.path(),
        "init",
        &[],
        "legacy_history_migrates_to_journal",
    );

    let journal = fs::read_to_string(tmp.journal()).expect("应生成 learning.tsv");
    assert!(journal.starts_with("# xime-learning v1\n"));
    assert!(journal.contains("A\t1700000002\t2\t你好\n"), "{journal}");
    assert!(journal.contains("A\t1700000001\t7\t世界\n"), "{journal}");
    assert!(!tmp.legacy().exists(), "history.tsv 应被改名");
    let migrated = fs::read_to_string(tmp.migrated()).expect("应保留 history.tsv.migrated");
    assert_eq!(migrated, original);
}

#[test]
fn compaction_triggers_and_replays() {
    let tmp = TempDir::new("compact");
    let mut content = String::from("# xime-learning v1\n");
    for i in 0..19_996u32 {
        let word = format!("词{:02}", i % 100);
        // 间隔需同时大于 10s 连续选词窗口与 15s 同键改选回滚窗口。
        let ts = 1_700_000_000u64 + u64::from(i) * 16;
        content.push_str(&format!("P\t{ts}\tnihao\t{word}\n"));
    }
    fs::write(tmp.journal(), content).unwrap();

    run_worker(
        tmp.path(),
        "compact",
        &[],
        "compaction_triggers_and_replays",
    );

    let journal = fs::read_to_string(tmp.journal()).expect("压缩后应仍有 learning.tsv");
    let lines: Vec<&str> = journal.lines().collect();
    assert_eq!(lines.first().copied(), Some("# xime-learning v1"));
    assert!(
        lines.iter().all(|line| !line.starts_with("P\t")),
        "压缩后不应留下逐条 P 事件:\n{journal}"
    );
    let mut a_lines = 0;
    let mut k_lines = 0;
    let mut renyao_count = None;
    for line in &lines[1..] {
        let parts: Vec<&str> = line.split('\t').collect();
        if parts.first().copied() == Some("A") {
            a_lines += 1;
            if parts.len() == 4 && parts[3] == "呢号" {
                renyao_count = Some(parts[2].parse::<u32>().unwrap());
            }
        } else if parts.first().copied() == Some("K") {
            k_lines += 1;
        }
    }
    assert_eq!(a_lines, 101, "应为 100 个种子词 + 呢号 各一条 A 快照");
    assert_eq!(k_lines, 101, "按-key 快照应覆盖 100 个种子词 + 呢号");
    assert_eq!(renyao_count, Some(4));
    assert!(
        lines.len() <= 210,
        "压缩后行数应显著收缩，实际 {}",
        lines.len()
    );

    run_worker(
        tmp.path(),
        "verify_compact",
        &[],
        "compaction_triggers_and_replays(verify)",
    );
}

#[test]
fn concurrent_processes_append_without_loss() {
    let tmp = TempDir::new("concurrent");
    let mut children = Vec::new();
    for id in 0..8u32 {
        let id = id.to_string();
        let child = worker_command(tmp.path(), "append", &[("XIME_E2E_WORKER_ID", &id)])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap_or_else(|e| panic!("启动并发写子进程失败: {e}"));
        children.push(child);
    }
    for (id, child) in children.into_iter().enumerate() {
        wait_worker(
            child,
            &format!("concurrent_processes_append_without_loss(worker {id})"),
        );
    }

    let journal = fs::read_to_string(tmp.journal()).expect("应生成 learning.tsv");
    let mut lines = journal.lines();
    assert_eq!(lines.next(), Some("# xime-learning v1"));
    let mut seen = HashSet::new();
    let mut count = 0usize;
    for line in lines {
        let parts: Vec<&str> = line.split('\t').collect();
        assert_eq!(parts.len(), 4, "出现截断/损坏行: {line:?}");
        assert_eq!(parts[0], "P");
        assert!(parts[1].parse::<u64>().is_ok());
        assert_eq!(parts[2], "nihao");
        assert!(seen.insert(parts[3].to_string()), "重复记录: {}", parts[3]);
        count += 1;
    }
    assert_eq!(count, 400, "8 进程 × 50 次应完整落盘 400 条");
    let expected: HashSet<String> = (0..8u32)
        .flat_map(|id| (0..50u32).map(move |i| format!("词{id}_{i}")))
        .collect();
    assert_eq!(seen, expected);
}

#[test]
fn learning_off_still_reads_and_allows_user_words() {
    let tmp = TempDir::new("off");
    let seed = "# xime-learning v1\nA\t1700000000\t500\t呢号\n";
    fs::write(tmp.journal(), seed).unwrap();

    run_worker(
        tmp.path(),
        "off",
        &[("XIME_LEARNING", "off")],
        "learning_off_still_reads_and_allows_user_words",
    );

    let journal = fs::read_to_string(tmp.journal()).unwrap();
    assert!(journal.contains("A\t1700000000\t500\t呢号\n"), "{journal}");
    assert!(
        journal.contains("\tceshi\t测试\t123456\n"),
        "手动用户词仍应写入: {journal}"
    );
    assert!(journal.lines().all(|line| !line.starts_with("P\t")));
    assert!(!journal.contains("你好"));
    assert_eq!(
        journal.lines().count(),
        3,
        "应只有 header + A + U 三行: {journal}"
    );
}

#[test]
fn sensitive_context_never_records() {
    let tmp = TempDir::new("sensitive");
    run_worker(
        tmp.path(),
        "sensitive",
        &[],
        "sensitive_context_never_records",
    );

    let journal = fs::read_to_string(tmp.journal()).expect("对照组的普通上屏应生成日志");
    let p_lines: Vec<&str> = journal.lines().filter(|l| l.starts_with("P\t")).collect();
    assert_eq!(
        p_lines.len(),
        1,
        "只应记录退出密码框后的那一次上屏: {journal}"
    );
    assert!(p_lines[0].ends_with("\tnihao\t你好"), "{:?}", p_lines[0]);
}

#[test]
fn typo_accept_records_y_and_persists() {
    let tmp = TempDir::new("typo_accept");
    run_worker(
        tmp.path(),
        "typo_accept",
        &[],
        "typo_accept_records_y_and_persists",
    );
    let journal = fs::read_to_string(tmp.journal()).unwrap();
    assert!(journal.lines().any(|l| l.starts_with("P\t")), "{journal}");
    assert!(
        journal.lines().any(|l| l.starts_with("Y\t")),
        "确认错拼应写 Y: {journal}"
    );
    assert!(
        journal.contains("\tn\thap\thao\n"),
        "Y 应记录固定点对: {journal}"
    );
    run_worker(
        tmp.path(),
        "typo_verify_pairs",
        &[],
        "typo_accept_records_y_and_persists(verify)",
    );
}

#[test]
fn typo_reject_records_n_for_top_correction() {
    let tmp = TempDir::new("typo_reject");
    run_worker(
        tmp.path(),
        "typo_reject",
        &[],
        "typo_reject_records_n_for_top_correction",
    );
    let journal = fs::read_to_string(tmp.journal()).unwrap();
    assert!(journal.lines().any(|l| l.starts_with("N\t")), "{journal}");
    assert!(!journal.lines().any(|l| l.starts_with("Y\t")), "{journal}");
}

#[test]
fn typo_suppress_blocks_future_corrections() {
    let tmp = TempDir::new("typo_suppress");
    run_worker(
        tmp.path(),
        "typo_suppress",
        &[],
        "typo_suppress_blocks_future_corrections",
    );
    let journal = fs::read_to_string(tmp.journal()).unwrap();
    assert!(journal.contains("\tS\t") || journal.lines().any(|l| l.starts_with("S\t")));
    assert!(!journal.lines().any(|l| l.starts_with("P\t")), "{journal}");
}

#[test]
fn typo_suppress_twice_becomes_permanent() {
    let tmp = TempDir::new("typo_suppress_twice");
    run_worker(
        tmp.path(),
        "typo_suppress_twice",
        &[],
        "typo_suppress_twice_becomes_permanent",
    );
    let journal = fs::read_to_string(tmp.journal()).unwrap();
    assert_eq!(
        journal
            .lines()
            .filter(|line| line.starts_with("S\t"))
            .count(),
        2,
        "{journal}"
    );
}

#[test]
fn typo_learning_off_records_p_only() {
    let tmp = TempDir::new("typo_off");
    run_worker(
        tmp.path(),
        "typo_off",
        &[("XIME_TYPO_LEARNING", "off")],
        "typo_learning_off_records_p_only",
    );
}

#[test]
fn user_word_overrides_existing_builtin_ranking() {
    let tmp = TempDir::new("user_word_builtin");
    run_worker(
        tmp.path(),
        "user_word_promotes_builtin",
        &[],
        "user_word_overrides_existing_builtin_ranking",
    );
    let journal = fs::read_to_string(tmp.journal()).unwrap();
    assert!(journal.contains("\tbenji\t本机\t1000000\n"), "{journal}");
}

#[test]
fn continuous_picks_and_retype_correction_roundtrip() {
    let tmp = TempDir::new("continuous_retype");
    run_worker(
        tmp.path(),
        "continuous_and_retype",
        &[],
        "continuous_picks_and_retype_correction_roundtrip",
    );
    run_worker(
        tmp.path(),
        "verify_continuous",
        &[],
        "continuous_picks_and_retype_correction_roundtrip(verify)",
    );
}

#[test]
fn maybe_reload_applies_external_journal_changes() {
    let tmp = TempDir::new("reload_external");
    run_worker(
        tmp.path(),
        "reload_external",
        &[],
        "maybe_reload_applies_external_journal_changes",
    );
}

#[test]
fn typo_learning_shadow_records_without_decoding_effect() {
    let tmp = TempDir::new("typo_shadow");
    run_worker(
        tmp.path(),
        "typo_shadow",
        &[("XIME_TYPO_LEARNING", "shadow")],
        "typo_learning_shadow_records_without_decoding_effect",
    );
}
