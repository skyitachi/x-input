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
        other => panic!("未知 e2e case: {other}"),
    }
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
        let ts = 1_700_000_000u64 + u64::from(i) * 11;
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
    let mut renyao_count = None;
    for line in &lines[1..] {
        let parts: Vec<&str> = line.split('\t').collect();
        if parts.first().copied() == Some("A") {
            a_lines += 1;
            if parts.len() == 4 && parts[3] == "呢号" {
                renyao_count = Some(parts[2].parse::<u32>().unwrap());
            }
        }
    }
    assert_eq!(a_lines, 101, "应为 100 个种子词 + 呢号 各一条 A 快照");
    assert_eq!(renyao_count, Some(4));
    assert!(
        lines.len() <= 110,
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
