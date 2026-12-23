//! End-to-end tests for the Rust CLI. These cover the behaviours that were
//! added on top of the Python parity surface: dirty-tree guards, project
//! gates, the `next` scheduler, `show` budget controls, and archive.

use assert_cmd::Command;
use std::path::{Path, PathBuf};
use std::process::Output;

struct Fixture {
    dir: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let f = Fixture { dir };
        f.git(&["init", "-q"]);
        f.git(&["config", "user.email", "t@example.invalid"]);
        f.git(&["config", "user.name", "test"]);
        f.ok(&["init"]);
        f.git(&["add", "-A"]);
        f.git(&["commit", "-qm", "init: scaffold"]);
        f
    }

    fn path(&self) -> &Path {
        self.dir.path()
    }

    fn cmd(&self) -> Command {
        let mut c = Command::cargo_bin("w1mer").unwrap();
        c.current_dir(self.path());
        c
    }

    /// Run the binary from a directory below the project root.
    fn cmd_in(&self, dir: &str) -> Command {
        let mut c = Command::cargo_bin("w1mer").unwrap();
        c.current_dir(self.path().join(dir));
        c
    }

    fn run(&self, args: &[&str]) -> Output {
        self.cmd().args(args).output().unwrap()
    }

    fn ok(&self, args: &[&str]) -> String {
        let out = self.run(args);
        assert!(
            out.status.success(),
            "w1mer {args:?} failed:\n{}\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).to_string()
    }

    fn fail(&self, args: &[&str]) -> String {
        let out = self.run(args);
        assert!(!out.status.success(), "w1mer {args:?} unexpectedly passed");
        String::from_utf8_lossy(&out.stderr).to_string()
    }

    fn git(&self, args: &[&str]) {
        let st = std::process::Command::new("git")
            .args(args)
            .current_dir(self.path())
            .status()
            .unwrap();
        assert!(st.success(), "git {args:?} failed");
    }

    /// Run git in the nested `.w1mer` repo and capture stdout.
    fn w1mer_git(&self, args: &[&str]) -> String {
        let out = std::process::Command::new("git")
            .args(args)
            .current_dir(self.path().join(".w1mer"))
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?} in .w1mer failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).to_string()
    }

    /// Commit subjects of the nested `.w1mer` repo, newest first.
    fn w1mer_log(&self) -> String {
        self.w1mer_git(&["log", "--format=%s"])
    }

    fn w1mer_commit_count(&self) -> i64 {
        let out = std::process::Command::new("git")
            .args(["rev-list", "--count", "HEAD"])
            .current_dir(self.path().join(".w1mer"))
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).trim().parse().unwrap()
    }

    fn write(&self, rel: &str, content: &str) {
        let p = self.path().join(rel);
        if let Some(parent) = p.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(p, content).unwrap();
    }

    fn read(&self, rel: &str) -> String {
        std::fs::read_to_string(self.path().join(rel)).unwrap()
    }

    fn exists(&self, rel: &str) -> bool {
        self.path().join(rel).exists()
    }

    /// Append extra schema keys (gates, show_exclude, frozen_sections).
    fn schema_append(&self, extra: &str) {
        let p = self.path().join(".w1mer/schema.yaml");
        let mut text = std::fs::read_to_string(&p).unwrap();
        text.push('\n');
        text.push_str(extra);
        std::fs::write(p, text).unwrap();
    }

    fn schema_replace(&self, from: &str, to: &str) {
        let p = self.path().join(".w1mer/schema.yaml");
        let text = std::fs::read_to_string(&p).unwrap();
        assert!(text.contains(from), "schema has no {from:?}");
        std::fs::write(p, text.replace(from, to)).unwrap();
    }

    /// Mark a ledger role done directly (the `role done` command lands in a
    /// later batch; tests set the field the completeness gate reads).
    fn mark_done(&self, task: &str, role: &str) {
        let mut v: serde_json::Value =
            serde_json::from_str(&self.read(".w1mer/STATE.json")).unwrap();
        v["tasks"][task]["roles"][role]["done"] = serde_json::json!(true);
        let text = serde_json::to_string_pretty(&v).unwrap() + "\n";
        self.write(".w1mer/STATE.json", &text);
    }
}

fn full_batch(f: &Fixture, task: &str, kind: &str) {
    f.ok(&["batch", "start", task, "--type", kind]);
    let roles: &[&str] = if kind == "sub" {
        &["fixer"]
    } else {
        &["reviewer", "implementer", "explorer"]
    };
    for role in roles {
        f.ok(&["role", "join", task, role]);
        // The completeness gate reads `done`: a finished batch needs every
        // expected role marked done, not just joined.
        f.mark_done(task, role);
    }
}

#[test]
fn init_and_create_entries() {
    let f = Fixture::new();
    f.ok(&["new", "task", "--section", "perf", "--title", "第一条"]);
    f.ok(&["new", "task", "--parent", "01", "--title", "子任务"]);
    f.ok(&["new", "detail", "--parent", "01", "--title", "方案"]);
    f.ok(&["new", "review", "--parent", "01"]);
    let list = f.ok(&["list"]);
    assert!(list.contains("01"));
    assert!(list.contains("01.1"));
    assert!(!list.contains("*  01"), "the star marker moved to --full");
    assert!(f.ok(&["list", "--full"]).contains("*  01"));
    assert!(f.exists(".w1mer/detail/01.md"));
    assert!(f.exists(".w1mer/tasks/01/review.md"));
    let task_file = f.read(".w1mer/tasks/01/task.toml");
    assert!(task_file.contains("detail/01.md"), "{task_file}");
    let json: serde_json::Value = serde_json::from_str(&f.ok(&["list", "--json"])).unwrap();
    assert_eq!(json["tasks"][0]["id"], "01");
    assert_eq!(json["types"]["detail"][0]["id"], "01");
}

#[test]
fn w1mer_is_a_nested_repo_that_commits_every_mutation() {
    let f = Fixture::new();
    // init created the archive repo with an initial commit.
    assert!(f.exists(".w1mer/.git"));
    let log = f.w1mer_log();
    assert!(log.contains("init: scaffold planning state"), "{log}");

    // Every mutation commits itself with a machine-generated message.
    f.ok(&["new", "task", "--section", "perf", "--title", "任务"]);
    assert!(f.w1mer_log().contains("new: task 01"), "{}", f.w1mer_log());
    f.ok(&["new", "detail", "--parent", "01", "--title", "方案"]);
    assert!(
        f.w1mer_log().contains("new: detail 01 (parent 01)"),
        "{}",
        f.w1mer_log()
    );
    f.ok(&["set", "task", "01", "--state", "done"]);
    assert!(
        f.w1mer_log().contains("set: 01 todo→done"),
        "{}",
        f.w1mer_log()
    );
    f.ok(&["defer", "01"]);
    assert!(f.w1mer_log().contains("defer: 01 →1"), "{}", f.w1mer_log());
    f.ok(&["build"]);
    assert!(
        f.w1mer_log()
            .lines()
            .any(|l| l.starts_with("build: doc_graph ")),
        "{}",
        f.w1mer_log()
    );
    f.ok(&["new", "task", "--section", "perf", "--title", "批次"]);
    f.ok(&["batch", "start", "02"]);
    assert!(
        f.w1mer_log().contains("batch-start: 02 base="),
        "{}",
        f.w1mer_log()
    );

    // Re-entrant ensure only refreshes the timestamp: no commit churn.
    let before = f.w1mer_commit_count();
    f.ok(&["batch", "ensure", "02"]);
    assert_eq!(f.w1mer_commit_count(), before, "ensure churned a commit");

    // archive moves the closed task tree and commits the move.
    f.ok(&["archive", "--keep-recent", "0"]);
    assert!(
        f.w1mer_log()
            .lines()
            .any(|l| l.starts_with("archive: ") && l.contains("closed task tree")),
        "{}",
        f.w1mer_log()
    );

    // Repeated init is idempotent: the clean archive gains no commit.
    let count = f.w1mer_commit_count();
    f.ok(&["init"]);
    assert_eq!(f.w1mer_commit_count(), count, "init was not idempotent");
    assert!(f.w1mer_log().contains("init: scaffold planning state"));
}

#[test]
fn nested_commit_is_scoped_to_the_files_the_command_wrote() {
    let f = Fixture::new();
    f.ok(&["new", "task", "--section", "perf", "--title", "任务"]);
    // An unrelated tracked archive file carries an uncommitted edit.
    f.write(".w1mer/ROADMAP.md", "unrelated dirty edit\n");

    f.ok(&["set", "task", "01", "--state", "done"]);

    // The mutation's commit contains its own task file and not the unrelated
    // dirty file, which stays modified in the working tree.
    let committed = f.w1mer_git(&["show", "--name-only", "--format=", "HEAD"]);
    assert!(committed.contains("tasks/01/task.toml"), "{committed}");
    assert!(!committed.contains("ROADMAP.md"), "{committed}");
    let task_toml = f.w1mer_git(&["show", "HEAD:tasks/01/task.toml"]);
    assert!(task_toml.contains("state = \"done\""), "{task_toml}");
    let status = f.w1mer_git(&["status", "--porcelain"]);
    assert!(status.contains("ROADMAP.md"), "{status}");
    assert!(status.contains(" M ROADMAP.md") || status.contains("M  ROADMAP.md"));
    assert_eq!(f.read(".w1mer/ROADMAP.md"), "unrelated dirty edit\n");
}

#[test]
fn init_adopts_a_pre_existing_archive_into_the_repo() {
    let f = Fixture::new();
    // Simulate a legacy project: an unversioned .w1mer from before the repo.
    std::fs::remove_dir_all(f.path().join(".w1mer")).unwrap();
    f.write(".w1mer/ROADMAP.md", "# legacy\n\n| # | Task | Doc | Status | Defer | Effect |\n|---|---|---|---|---|---|\n| 01 | 旧任务 | — | todo | 0 | |\n");
    let out = f.ok(&["init"]);
    assert!(out.contains("adopted"), "{out}");
    // The legacy content survived; the repo exists and captured it.
    assert!(f.read(".w1mer/ROADMAP.md").starts_with("# legacy"));
    assert!(f.exists(".w1mer/.git"));
    assert!(
        f.exists(".w1mer/schema.yaml"),
        "missing templates were not filled in"
    );
    let log = f.w1mer_log();
    assert!(log.contains("init: adopt existing planning state"), "{log}");
}

#[test]
fn list_short_default_full_and_id_views() {
    let f = Fixture::new();
    let long_title = "性".repeat(80);
    f.ok(&["new", "task", "--section", "perf", "--title", &long_title]);
    f.ok(&["set", "task", "01", "--effect", "第一个。还有第二句"]);
    f.ok(&["defer", "01"]);
    f.ok(&["new", "task", "--section", "perf", "--title", "未跳过任务"]);

    // Default: id + state + 60-character title; the defer marker only for a
    // non-zero counter.
    let list = f.ok(&["list"]);
    let cut = format!("{}…", "性".repeat(60));
    assert!(list.contains(&cut), "{list}");
    assert!(
        !list.contains(&long_title),
        "default must truncate the title"
    );
    assert!(list.contains("defer=1"), "a non-zero defer must show");
    let zero_line = list
        .lines()
        .find(|l| l.contains("未跳过任务"))
        .expect("the zero-defer row");
    assert!(!zero_line.contains("defer"), "{zero_line}");
    assert!(
        !list.contains("还有第二句"),
        "list never prints effect bodies"
    );

    // --full restores the old detail view.
    let full = f.ok(&["list", "--full"]);
    assert!(full.contains(&long_title), "{full}");
    assert!(full.contains("defer=1"), "{full}");
    assert!(full.contains("*  01"), "{full}");

    // --id prints one full row, effect included.
    let one = f.ok(&["list", "--id", "01"]);
    assert!(one.contains(&long_title), "{one}");
    assert!(one.contains("第一个。还有第二句"), "{one}");
    assert!(one.contains("state:  todo"), "{one}");
    assert!(one.contains("defer:  1"), "{one}");
    let err = f.fail(&["list", "--id", "99"]);
    assert!(err.contains("not found"), "{err}");

    // --json keeps every field regardless of the short default.
    let json: serde_json::Value = serde_json::from_str(&f.ok(&["list", "--json"])).unwrap();
    assert_eq!(json["tasks"][0]["title"], long_title);
    assert_eq!(json["tasks"][0]["defer"], 1);
}

#[test]
fn brief_is_a_self_contained_status_card() {
    let f = Fixture::new();
    // 12 open tasks spread over two sections.
    for i in 0..12 {
        let section = if i % 2 == 0 { "perf" } else { "bug" };
        f.ok(&[
            "new",
            "task",
            "--section",
            section,
            "--title",
            &format!("任务{i}"),
        ]);
    }
    f.ok(&["batch", "start", "01"]);
    f.ok(&["role", "join", "01", "reviewer"]);

    let out = f.ok(&["brief"]);
    assert!(out.contains("current: 01"), "{out}");
    assert!(out.contains("perf: 6"), "{out}");
    assert!(out.contains("bug: 6"), "{out}");
    assert!(out.contains("total: 12"), "{out}");
    assert!(out.contains("roles: reviewer=working"), "{out}");
    // Oldest 10 are listed (01..=10); 11 and 12 sink.
    assert!(out.contains("  10 "), "{out}");
    assert!(!out.contains("\n  11 "), "{out}");
    assert!(!out.contains("\n  12 "), "{out}");
    assert!(out.lines().count() <= 200, "brief exceeded its line budget");
    // No push counter file: the section is omitted entirely.
    assert!(!out.contains("ci push"), "{out}");
}

#[test]
fn brief_includes_the_ci_push_counter_when_present() {
    let f = Fixture::new();
    f.ok(&["new", "task", "--section", "perf", "--title", "任务"]);
    f.write(
        ".w1mer/ci_push_state.json",
        r#"{"batches_since_push": 3, "last_push": "abc1234"}"#,
    );
    let out = f.ok(&["brief"]);
    assert!(out.contains("current: none"), "{out}");
    assert!(out.contains("batches_since_push: 3"), "{out}");
    assert!(out.contains("last_push: abc1234"), "{out}");
}

#[test]
fn show_brief_is_three_lines() {
    let f = Fixture::new();
    f.ok(&["new", "task", "--section", "perf", "--title", "修字符串"]);
    f.ok(&["batch", "start", "01"]);

    // An in-progress batch still summarizes (no end yet).
    let mid = f.ok(&["show", "01", "--brief"]);
    assert!(mid.contains("(in progress)"), "{mid}");

    f.ok(&["role", "join", "01", "reviewer"]);
    f.ok(&["role", "join", "01", "implementer"]);
    f.ok(&["role", "join", "01", "explorer"]);
    f.write("a.txt", "one\n");
    f.git(&["add", "-A"]);
    f.git(&["commit", "-qm", "fix: 修字符串"]);
    f.ok(&["batch", "end", "01"]);
    f.ok(&[
        "set",
        "task",
        "01",
        "--state",
        "done",
        "--effect",
        "修好了。后面还有很长的内容",
    ]);

    let out = f.ok(&["show", "01", "--brief"]);
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines.len(), 3, "{out}");
    assert!(
        lines[0].starts_with("01") && lines[0].contains("修字符串"),
        "{out}"
    );
    // The first sentence stops at the first `。`.
    assert!(
        lines[1].starts_with("done") && lines[1].contains("修好了"),
        "{out}"
    );
    assert!(!lines[1].contains("后面"), "{out}");
    assert!(lines[2].starts_with("1 commits"), "{out}");
}

#[test]
fn doc_graph_nodes_carry_states_and_list_defaults_to_open() {
    let f = Fixture::new();
    f.ok(&["new", "bug", "--title", "还开着"]);
    f.ok(&["new", "bug", "--title", "已经修好"]);
    f.ok(&["set", "bug", "B002", "--state", "fixed"]);
    f.ok(&["build"]);

    let graph: serde_json::Value = serde_json::from_str(&f.read(".w1mer/doc_graph.json")).unwrap();
    let nodes = graph["nodes"].as_array().unwrap();
    let state_of = |id: &str| {
        nodes
            .iter()
            .find(|n| n["kind"] == "doc" && n["id"] == id)
            .and_then(|n| n["state"].as_str())
            .unwrap_or("")
            .to_string()
    };
    assert_eq!(state_of("B001"), "open");
    assert_eq!(state_of("B002"), "fixed");

    // The human list view mirrors the split: closed entries sink by default.
    let list = f.ok(&["list", "--type", "bug"]);
    assert!(list.contains("B001"), "{list}");
    assert!(!list.contains("B002"), "{list}");
    let all = f.ok(&["list", "--type", "bug", "--all"]);
    assert!(all.contains("B002"), "{all}");

    // --json keeps every entry regardless of the split.
    let json: serde_json::Value =
        serde_json::from_str(&f.ok(&["list", "--type", "bug", "--json"])).unwrap();
    assert_eq!(json["entries"]["bug"].as_array().unwrap().len(), 2);
}

#[test]
fn list_id_falls_back_to_the_archive_tree() {
    let f = Fixture::new();
    // The archive is a directory tree with no markers at all; the id
    // lookup must find a task that only lives under tasks_archive/.
    let dir = f.path().join(".w1mer/tasks_archive/99");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("task.toml"),
        "id = \"99\"\nstate = \"done\"\nsection = \"perf\"\ndefer = 0\ndoc = \"—\"\ntitle = \"archived task\"\neffect = \"已收尾\"\nbody = \"\"\n",
    )
    .unwrap();
    let one = f.ok(&["list", "--id", "99"]);
    assert!(one.contains("archived task"), "{one}");
    assert!(one.contains("[perf]"), "{one}");
    assert!(one.contains("已收尾"), "{one}");
}

#[test]
fn commands_find_the_project_root_from_a_nested_subdirectory() {
    let f = Fixture::new();
    f.ok(&["new", "task", "--section", "perf", "--title", "嵌套目录"]);
    std::fs::create_dir_all(f.path().join("sub/deep")).unwrap();

    let list = f.cmd_in("sub/deep").arg("list").output().unwrap();
    assert!(
        list.status.success(),
        "list from sub/deep failed: {}",
        String::from_utf8_lossy(&list.stderr)
    );
    assert!(
        String::from_utf8_lossy(&list.stdout).contains("嵌套目录"),
        "list did not read the project archive: {}",
        String::from_utf8_lossy(&list.stdout)
    );

    let status = f.cmd_in("sub/deep").arg("status").output().unwrap();
    assert!(
        status.status.success(),
        "status from sub/deep failed: {}",
        String::from_utf8_lossy(&status.stderr)
    );
    assert!(
        String::from_utf8_lossy(&status.stdout).contains("no active batch"),
        "{}",
        String::from_utf8_lossy(&status.stdout)
    );
}

#[test]
fn batch_lifecycle_and_gate() {
    let f = Fixture::new();
    f.ok(&["new", "task", "--section", "perf", "--title", "任务"]);
    f.ok(&["batch", "start", "01"]);
    f.ok(&["role", "join", "01", "reviewer"]);
    f.ok(&["role", "join", "01", "explorer"]);
    // Missing implementer: the next unrelated batch is blocked.
    f.ok(&["new", "task", "--section", "perf", "--title", "下一个"]);
    let err = f.fail(&["batch", "start", "02"]);
    assert!(err.contains("INCOMPLETE"), "{err}");
    // A repair sub-batch is the escape hatch.
    f.ok(&["batch", "start", "01.1", "--type", "sub"]);
    let status = f.ok(&["status"]);
    assert!(status.contains("current: 01.1"));
}

#[test]
fn batch_start_rejects_type_mismatch_and_closed_reuse() {
    let f = Fixture::new();
    f.ok(&["new", "task", "--section", "perf", "--title", "任务"]);
    f.ok(&["batch", "start", "01"]);
    let err = f.fail(&["batch", "start", "01", "--type", "sub", "--allow-dirty"]);
    assert!(err.contains("already recorded as a main batch"), "{err}");

    full_batch(&f, "01", "main");
    f.git(&["add", "-A"]);
    f.git(&["commit", "-qm", "feat: one"]);
    f.ok(&["batch", "end", "01"]);
    let err = f.fail(&["batch", "start", "01", "--allow-dirty"]);
    assert!(err.contains("already closed"), "{err}");
    let err = f.fail(&["batch", "ensure", "01"]);
    assert!(err.contains("already closed"), "{err}");
}

#[test]
fn empty_incomplete_main_batch_can_restart() {
    let f = Fixture::new();
    f.ok(&["new", "task", "--section", "perf", "--title", "任务"]);
    f.ok(&["batch", "start", "01"]);
    f.ok(&["role", "join", "01", "implementer"]);
    let started: serde_json::Value = serde_json::from_str(&f.read(".w1mer/STATE.json")).unwrap();
    let base = started["tasks"]["01"]["base"].as_str().unwrap().to_string();

    let out = f.run(&["batch", "end", "01"]);
    assert!(out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("INCOMPLETE"), "{stderr}");
    let closed: serde_json::Value = serde_json::from_str(&f.read(".w1mer/STATE.json")).unwrap();
    assert_eq!(closed["tasks"]["01"]["end"].as_str(), Some(base.as_str()));
    assert_eq!(
        closed["tasks"]["01"]["delivered_by"].as_str(),
        Some("incomplete")
    );

    // The empty incomplete main batch can be retried under the same id.
    f.ok(&["batch", "start", "01"]);
    let status = f.ok(&["status"]);
    assert!(status.contains("current: 01"), "{status}");
    assert!(status.contains("IN PROGRESS"), "{status}");
    assert!(!status.contains("delivered_by:"), "{status}");
    let reset: serde_json::Value = serde_json::from_str(&f.read(".w1mer/STATE.json")).unwrap();
    let entry = &reset["tasks"]["01"];
    assert!(entry["end"].is_null(), "{entry}");
    assert!(entry["ended"].is_null(), "{entry}");
    assert!(entry["delivered_by"].is_null(), "{entry}");
    assert!(entry["missing_roles"].is_null(), "{entry}");
    assert!(entry["also_joined"].is_null(), "{entry}");
    assert_eq!(entry["base"].as_str(), Some(base.as_str()), "{entry}");
    assert_eq!(
        entry["artifacts_copied"].as_str(),
        Some(base.as_str()),
        "{entry}"
    );
    for role in ["reviewer", "implementer", "explorer"] {
        assert_eq!(entry["roles"][role]["joined"], false, "{role}: {entry}");
    }

    // A normal retry gathers all roles and closes complete.
    for role in ["reviewer", "implementer", "explorer"] {
        f.ok(&["role", "join", "01", role]);
        f.mark_done("01", role);
    }
    f.write("work.txt", "done\n");
    f.git(&["add", "-A"]);
    f.git(&["commit", "-qm", "feat: work"]);
    f.ok(&["batch", "end", "01"]);
    let status = f.ok(&["status"]);
    assert!(status.contains("COMPLETE"), "{status}");
    assert!(status.contains("DONE"), "{status}");
    assert!(!status.contains("delivered_by:"), "{status}");
}

#[test]
fn incomplete_main_batch_with_commits_still_requires_sub_batch() {
    let f = Fixture::new();
    f.ok(&["new", "task", "--section", "perf", "--title", "任务"]);
    f.ok(&["batch", "start", "01"]);
    f.ok(&["role", "join", "01", "implementer"]);
    f.write("work.txt", "half done\n");
    f.git(&["add", "-A"]);
    f.git(&["commit", "-qm", "wip: work"]);

    let out = f.run(&["batch", "end", "01"]);
    assert!(out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("INCOMPLETE"), "{stderr}");
    let closed: serde_json::Value = serde_json::from_str(&f.read(".w1mer/STATE.json")).unwrap();
    assert_ne!(closed["tasks"]["01"]["base"], closed["tasks"]["01"]["end"]);
    assert_eq!(
        closed["tasks"]["01"]["delivered_by"].as_str(),
        Some("incomplete")
    );

    // Committed work cannot be discarded by restarting the same id.
    let err = f.fail(&["batch", "start", "01"]);
    assert!(err.contains("already closed"), "{err}");
    // The supported repair path is still a fresh sub-batch.
    f.ok(&["batch", "start", "01.1", "--type", "sub"]);
    let status = f.ok(&["status"]);
    assert!(status.contains("current: 01.1"), "{status}");
}

#[test]
fn completed_or_closed_batch_still_refuses_reopen() {
    let f = Fixture::new();
    f.ok(&["new", "task", "--section", "perf", "--title", "任务"]);
    full_batch(&f, "01", "main");
    f.write("work.txt", "done\n");
    f.git(&["add", "-A"]);
    f.git(&["commit", "-qm", "feat: one"]);
    f.ok(&["batch", "end", "01"]);
    let err = f.fail(&["batch", "start", "01"]);
    assert!(err.contains("already closed"), "{err}");

    // An empty incomplete record on a task that is already closed also stays
    // closed: only an open task may be retried.
    f.ok(&["new", "task", "--section", "perf", "--title", "下一个"]);
    f.ok(&["batch", "start", "02"]);
    f.ok(&["role", "join", "02", "implementer"]);
    let out = f.run(&["batch", "end", "02"]);
    assert!(out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("INCOMPLETE"), "{stderr}");
    f.ok(&["set", "task", "02", "--state", "done"]);
    let err = f.fail(&["batch", "start", "02"]);
    assert!(err.contains("already closed"), "{err}");
}

#[test]
fn ensure_warns_when_the_recorded_type_wins() {
    let f = Fixture::new();
    f.ok(&["new", "task", "--section", "perf", "--title", "任务"]);
    f.ok(&["batch", "start", "01"]);
    let out = f.run(&["batch", "ensure", "01", "--type", "sub"]);
    assert!(out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("keeping the recorded type"), "{err}");
    let status = f.ok(&["status"]);
    assert!(status.contains("type=main"), "{status}");
}

#[test]
fn fixer_can_deliver_a_main_batch() {
    let f = Fixture::new();
    f.ok(&["new", "task", "--section", "perf", "--title", "任务"]);
    f.ok(&["batch", "start", "01"]);
    f.ok(&["role", "join", "01", "reviewer"]);
    f.ok(&["role", "join", "01", "explorer"]);
    f.ok(&["role", "join", "01", "fixer"]);
    let out = f.run(&["batch", "end", "01"]);
    assert!(String::from_utf8_lossy(&out.stderr).contains("delivered by fixer"));
    let status = f.ok(&["status"]);
    assert!(status.contains("delivered_by: fixer"));
}

#[test]
fn sub_batch_requires_a_fixer_only() {
    let f = Fixture::new();
    f.ok(&["new", "task", "--section", "perf", "--title", "任务"]);
    f.ok(&["batch", "start", "01.1", "--type", "sub"]);
    // The reviewer of the parent main batch is not a member of the repair round.
    let err = f.fail(&["role", "join", "01.1", "reviewer"]);
    assert!(err.contains("not expected"), "{err}");
    full_batch(&f, "01.1", "sub");
    f.ok(&["batch", "end", "01.1"]);
    let status = f.ok(&["status"]);
    assert!(status.contains("COMPLETE"), "{status}");
}

#[test]
fn batch_end_rebuilds_stale_doc_graph() {
    let f = Fixture::new();
    f.ok(&["new", "task", "--section", "perf", "--title", "任务"]);
    f.ok(&["batch", "start", "01"]);
    f.ok(&["new", "detail", "--parent", "01", "--title", "方案"]);
    assert!(
        !f.read(".w1mer/doc_graph.json").contains("detail/01.md"),
        "fixture graph should still be stale before batch-end"
    );

    f.ok(&["batch", "end", "01"]);
    assert!(
        f.read(".w1mer/doc_graph.json").contains("detail/01.md"),
        "batch-end did not rebuild doc_graph.json"
    );
}

#[test]
fn dirty_tree_blocks_boundaries_but_not_ensure() {
    let f = Fixture::new();
    f.ok(&["new", "task", "--section", "perf", "--title", "任务"]);
    f.write("tracked.txt", "one\n");
    f.git(&["add", "tracked.txt"]);
    f.git(&["commit", "-qm", "test: add file"]);

    // batch-start refuses a dirty tree...
    f.write("tracked.txt", "two\n");
    let err = f.fail(&["batch", "start", "01"]);
    assert!(err.contains("not clean"), "{err}");
    // ...but a sub-agent must still be able to join (implementer is editing).
    f.ok(&["batch", "ensure", "01"]);
    // Explicit recovery is allowed.
    f.ok(&["batch", "start", "01", "--allow-dirty"]);

    f.ok(&["role", "join", "01", "reviewer"]);
    f.ok(&["role", "join", "01", "implementer"]);
    f.ok(&["role", "join", "01", "explorer"]);
    // batch-end refuses while the task's work is uncommitted.
    let err = f.fail(&["batch", "end", "01"]);
    assert!(err.contains("dirty tree"), "{err}");
    f.git(&["add", "-A"]);
    f.git(&["commit", "-qm", "feat: work"]);
    f.ok(&["batch", "end", "01"]);
}

#[test]
fn project_gates_are_enforced() {
    let f = Fixture::new();
    f.schema_append("gates:\n  batch_end:\n    - \"test -f GATE_OK\"\n");
    f.write("GATE_OK", "");
    f.git(&["add", "GATE_OK"]);
    f.git(&["commit", "-qm", "test: gate marker"]);
    f.ok(&["new", "task", "--section", "perf", "--title", "任务"]);
    full_batch(&f, "01", "main");

    // The gate runs before the dirty check: a missing marker fails the close.
    std::fs::remove_file(f.path().join("GATE_OK")).unwrap();
    let err = f.fail(&["batch", "end", "01"]);
    assert!(err.contains("gate failed"), "{err}");
    f.git(&["checkout", "--", "GATE_OK"]);
    f.ok(&["batch", "end", "01"]);
    // On-demand gate run works too.
    f.ok(&["gate", "--phase", "batch_end"]);
}

#[test]
fn batch_hooks_run_best_effort_and_never_block() {
    let f = Fixture::new();
    f.ok(&["new", "task", "--section", "perf", "--title", "任务"]);
    // The batch_start hook writes a marker; the batch_end hook fails.
    f.schema_append(
        "hooks:\n  batch_start: [\"touch .w1mer/hook_marker\"]\n  batch_end: [\"exit 1\"]\n",
    );
    full_batch(&f, "01", "main");
    assert!(
        f.exists(".w1mer/hook_marker"),
        "the batch_start hook did not run"
    );

    // A failing batch_end hook warns with the command and the exit code,
    // and the boundary closes anyway.
    let out = f.run(&["batch", "end", "01"]);
    assert!(
        out.status.success(),
        "batch-end must survive a failing hook"
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("batch_end hook failed"), "{stderr}");
    assert!(stderr.contains("exit 1"), "{stderr}");

    // Doctor lists the configured hooks as an informational item.
    let dout = String::from_utf8_lossy(&f.run(&["doctor"]).stdout).to_string();
    assert!(dout.contains("batch hooks (batch_start:"), "{dout}");
}

#[test]
fn custom_type_can_link_its_doc_to_the_parent_task() {
    let f = Fixture::new();
    f.schema_replace(
        "  detail:\n",
        "  rfc:\n    dir: \"rfc\"\n    id: \"RFC_{seq:02}\"\n    file: \"{id}_{slug}.md\"\n    index: [id, title, task, state, doc]\n    states: [draft, final]\n    link_to_task_doc: true\n\n  detail:\n",
    );
    f.ok(&["new", "task", "--section", "perf", "--title", "父任务"]);
    f.ok(&["new", "rfc", "--parent", "01", "--title", "设计"]);
    assert!(f.exists(".w1mer/rfc/RFC_01_设计.md"));
    let task_file = f.read(".w1mer/tasks/01/task.toml");
    assert!(task_file.contains("rfc/RFC_01_设计.md"), "{task_file}");
}

#[test]
fn domain_order_applies_to_custom_type_prefixes() {
    let f = Fixture::new();
    f.schema_replace(
        "  detail:\n",
        "  proposal:\n    dir: \"plans\"\n    id: \"PLAN_{domain}_{seq:02}\"\n    file: \"{id}.md\"\n    index: [id, title, state]\n    states: [draft, done]\n    domains: [gc, api]\n\n  detail:\n",
    );
    // Create `api` first so only the declared domain order can put `gc` on top.
    f.ok(&["new", "proposal", "--domain", "api", "--title", "接口"]);
    f.ok(&["new", "proposal", "--domain", "gc", "--title", "回收"]);
    let list = f.ok(&["list", "--type", "proposal"]);
    let gc = list.find("PLAN_gc_01").expect("gc row missing");
    let api = list.find("PLAN_api_01").expect("api row missing");
    assert!(gc < api, "declared domain order ignored:\n{list}");
}

#[test]
fn next_computes_the_three_role_table() {
    let f = Fixture::new();
    f.ok(&["new", "task", "--section", "perf", "--title", "第一"]);
    f.ok(&["new", "task", "--section", "perf", "--title", "第二"]);
    f.ok(&["new", "task", "--section", "perf", "--title", "第三"]);
    full_batch(&f, "01", "main");
    f.ok(&["set", "task", "01", "--state", "done"]);
    f.git(&["add", "-A"]);
    f.git(&["commit", "-qm", "feat: one"]);
    f.ok(&["batch", "end", "01"]);

    let json: serde_json::Value = serde_json::from_str(&f.ok(&["next", "--json"])).unwrap();
    assert_eq!(json["mode"], "main");
    assert_eq!(json["reviewer"]["task"], "01");
    assert_eq!(json["implementer"]["task"], "02");
    assert_eq!(json["explorer"]["task"], "03");

    // An issue review switches the recommendation to a repair sub-batch.
    f.ok(&["set", "task", "01", "--state", "issue"]);
    let json: serde_json::Value = serde_json::from_str(&f.ok(&["next", "--json"])).unwrap();
    assert_eq!(json["mode"], "sub");
    assert_eq!(json["target"], "01");
    assert_eq!(json["fixer"]["task"], "01");
}

#[test]
fn next_json_sub_fixer_targets_the_reviewed_task() {
    let f = Fixture::new();
    f.ok(&["new", "task", "--section", "perf", "--title", "第一"]);
    f.ok(&["new", "task", "--section", "perf", "--title", "第二"]);
    full_batch(&f, "01", "main");
    f.ok(&["set", "task", "01", "--state", "done"]);
    f.git(&["add", "-A"]);
    f.git(&["commit", "-qm", "feat: one"]);
    f.ok(&["batch", "end", "01"]);

    // The review found issues, and an unrelated task outranks the issue row.
    f.ok(&["set", "task", "01", "--state", "issue"]);
    f.ok(&["new", "task", "--section", "perf", "--title", "第三"]);
    f.ok(&["defer", "03"]);

    let json: serde_json::Value = serde_json::from_str(&f.ok(&["next", "--json"])).unwrap();
    assert_eq!(json["mode"], "sub");
    assert_eq!(json["target"], "01");
    assert_eq!(json["implementer"], serde_json::Value::Null);
    assert_eq!(json["reviewer"], serde_json::Value::Null);
    assert_eq!(json["explorer"], serde_json::Value::Null);
    assert_eq!(json["batch"], "01.1");
    assert_eq!(json["fixer"]["task"], "01", "{json}");
    assert_eq!(json["fixer"]["review_doc"], "review/R_01.md");

    // The emitted batch id is actually usable for a repair round.
    f.ok(&["batch", "start", "01.1", "--type", "sub", "--allow-dirty"]);
    f.ok(&["role", "join", "01.1", "fixer"]);
}

#[test]
fn sub_mode_repairs_an_older_issue_task() {
    let f = Fixture::new();
    f.ok(&["new", "task", "--section", "perf", "--title", "第一"]);
    f.ok(&["new", "task", "--section", "perf", "--title", "第二"]);
    full_batch(&f, "01", "main");
    f.ok(&["set", "task", "01", "--state", "done"]);
    f.git(&["add", "-A"]);
    f.git(&["commit", "-qm", "feat: one"]);
    f.ok(&["batch", "end", "01"]);

    full_batch(&f, "02", "main");
    f.ok(&["set", "task", "02", "--state", "done"]);
    f.git(&["add", "-A"]);
    f.git(&["commit", "-qm", "feat: two"]);
    f.ok(&["batch", "end", "02"]);

    // The reviewer of batch 02 flags task 01; `prev` is still the clean task 02.
    f.ok(&["set", "task", "01", "--state", "issue"]);
    let json: serde_json::Value = serde_json::from_str(&f.ok(&["next", "--json"])).unwrap();
    assert_eq!(json["mode"], "sub", "{json}");
    assert_eq!(json["target"], "01", "{json}");
    assert_eq!(json["batch"], "01.1", "{json}");
    assert_eq!(json["fixer"]["task"], "01", "{json}");
    assert_eq!(json["reviewer"], serde_json::Value::Null);
}

#[test]
fn sub_batch_fix_is_scheduled_for_re_review_in_next_main_batch() {
    let f = Fixture::new();
    f.ok(&["new", "task", "--section", "perf", "--title", "第一"]);
    full_batch(&f, "01", "main");
    f.ok(&["set", "task", "01", "--state", "done"]);
    f.git(&["add", "-A"]);
    f.git(&["commit", "-qm", "feat: one"]);
    f.ok(&["batch", "end", "01"]);

    // The reviewer flags task 01: `next` recommends a fresh repair ledger id.
    f.ok(&["set", "task", "01", "--state", "issue"]);
    f.git(&["add", "-A"]);
    f.git(&["commit", "-qm", "chore: flag 01"]);
    let json: serde_json::Value = serde_json::from_str(&f.ok(&["next", "--json"])).unwrap();
    assert_eq!(json["mode"], "sub", "{json}");
    assert_eq!(json["batch"], "01.1", "{json}");
    assert_eq!(json["target"], "01", "{json}");

    // The fixer repairs 01 under ledger id 01.1 and closes that sub-batch.
    full_batch(&f, "01.1", "sub");
    f.write("fix.txt", "repaired\n");
    f.git(&["add", "-A"]);
    f.git(&["commit", "-qm", "fix: repair one"]);
    f.ok(&["set", "task", "01", "--state", "done"]);
    f.git(&["add", "-A"]);
    f.git(&["commit", "-qm", "chore: mark 01 done"]);
    f.ok(&["batch", "end", "01.1"]);

    // `01.1` has no ROADMAP row; the reviewer must still target task 01.
    let json: serde_json::Value = serde_json::from_str(&f.ok(&["next", "--json"])).unwrap();
    assert_eq!(json["mode"], "main", "{json}");
    assert_eq!(json["reviewer"]["task"], "01", "{json}");
    assert_eq!(json["reviewer"]["batch"], "01.1", "{json}");
    assert_eq!(json["reviewer"]["status"], "done", "{json}");
    let text = f.ok(&["next"]);
    assert!(text.contains("reviewer:    01"), "{text}");
    assert!(text.contains("batch=01.1"), "{text}");
}

#[test]
fn next_and_doctor_honor_a_custom_review_type() {
    let f = Fixture::new();
    f.schema_replace("dir: \"review\"", "dir: \"audit\"");
    f.schema_replace("id: \"R_{roadmap}\"", "id: \"A_{roadmap}\"");
    f.ok(&["new", "task", "--section", "perf", "--title", "任务"]);
    f.ok(&["new", "task", "--section", "perf", "--title", "下一个"]);
    full_batch(&f, "01", "main");
    f.ok(&["set", "task", "01", "--state", "done"]);
    f.git(&["add", "-A"]);
    f.git(&["commit", "-qm", "feat: one"]);
    f.ok(&["batch", "end", "01"]);

    let json: serde_json::Value = serde_json::from_str(&f.ok(&["next", "--json"])).unwrap();
    assert_eq!(json["reviewer"]["task"], "01", "{json}");
    assert_eq!(json["reviewer"]["review_doc"], "audit/A_01.md", "{json}");
    assert_eq!(json["reviewer"]["exists"], false, "{json}");

    f.ok(&["set", "task", "01", "--state", "reviewed"]);
    let out = f.ok(&["doctor", "--verbose"]);
    assert!(
        out.contains("reviewed but audit/A_01.md is missing"),
        "{out}"
    );
}

#[test]
fn next_skips_epics_with_open_children() {
    let f = Fixture::new();
    f.ok(&["new", "task", "--section", "perf", "--title", "史诗"]);
    f.ok(&["new", "task", "--parent", "01", "--title", "子任务一"]);
    f.ok(&["new", "task", "--parent", "01", "--title", "子任务二"]);
    let json: serde_json::Value = serde_json::from_str(&f.ok(&["next", "--json"])).unwrap();
    assert_eq!(json["implementer"]["task"], "01.1", "{json}");
    assert_eq!(json["explorer"]["task"], "01.2");
    let text = f.ok(&["next"]);
    assert!(text.contains("epic row"), "{text}");
}

#[test]
fn child_task_inherits_parent_section() {
    let f = Fixture::new();
    f.ok(&["new", "task", "--section", "bug", "--title", "父任务"]);
    f.ok(&["new", "task", "--parent", "01", "--title", "子任务"]);
    // The child's section comes from the parent's task file.
    let child = f.read(".w1mer/tasks/01/1/task.toml");
    assert!(child.contains("section = \"bug\""), "{child}");
    let parent = f.read(".w1mer/tasks/01/task.toml");
    assert!(parent.contains("section = \"bug\""), "{parent}");
}

#[test]
fn open_batch_is_resumed_not_rescheduled() {
    let f = Fixture::new();
    f.ok(&["new", "task", "--section", "perf", "--title", "任务"]);
    f.ok(&["batch", "start", "01"]);
    let json: serde_json::Value = serde_json::from_str(&f.ok(&["next", "--json"])).unwrap();
    assert_eq!(json["mode"], "resume");
    assert_eq!(json["current"], "01");
}

#[test]
fn re_rank_and_next_honor_custom_task_states() {
    let f = Fixture::new();
    f.schema_replace(
        "states: [todo, done, reviewed, issue]",
        "states: [todo, blocked, done, reviewed, issue, cancelled]",
    );
    f.schema_replace(
        "open_states: [todo, issue]",
        "open_states: [todo, issue, blocked]",
    );
    f.schema_replace(
        "closed_states: [done, reviewed]",
        "closed_states: [done, reviewed, cancelled]",
    );
    f.ok(&["new", "task", "--section", "perf", "--title", "一"]);
    f.ok(&["new", "task", "--section", "perf", "--title", "二"]);
    f.ok(&["new", "task", "--section", "perf", "--title", "三"]);
    f.ok(&["set", "task", "02", "--state", "blocked"]);
    f.ok(&["set", "task", "03", "--state", "cancelled"]);
    f.ok(&["defer", "02"]);
    f.ok(&["defer", "03"]);
    f.ok(&["defer", "03"]);

    f.ok(&["re-rank"]);
    // The display order is computed from the task tree: `list --all` shows
    // every schema state; the deferred open task comes first, then the
    // other open task; the custom closed state sinks to the bottom.
    let list = f.ok(&["list", "--all"]);
    let p02 = list.find("02").expect("row 02");
    let p01 = list.find("01").expect("row 01");
    let p03 = list.find("03").expect("row 03");
    assert!(p02 < p01 && p01 < p03, "{list}");
    // re-rank reset the closed task's defer counter.
    let t03 = f.read(".w1mer/tasks/03/task.toml");
    assert!(t03.contains("defer = 0"), "{t03}");
    assert!(t03.contains("cancelled"), "{t03}");

    let json: serde_json::Value = serde_json::from_str(&f.ok(&["next", "--json"])).unwrap();
    assert_eq!(json["implementer"]["task"], "02", "{json}");
    assert_eq!(json["explorer"]["task"], "01", "{json}");
}

#[test]
fn frozen_sections_stay_out_of_the_working_set() {
    let f = Fixture::new();
    f.schema_append("frozen_sections: [isolation]\n");
    let road = f.read(".w1mer/ROADMAP.md");
    let road = format!(
        "{}\n## 十六、隔离与大胆优化\n\n| # | Task | Doc | Status | Defer | Effect |\n|---|---|---|---|---|---|\n<!-- w1mer:task:isolation -->\n",
        road.trim_end()
    );
    std::fs::write(f.path().join(".w1mer/ROADMAP.md"), road).unwrap();
    f.ok(&["new", "task", "--section", "perf", "--title", "可执行"]);
    f.ok(&[
        "new",
        "task",
        "--section",
        "isolation",
        "--title",
        "冻结研究",
    ]);
    let list = f.ok(&["list"]);
    assert!(list.contains("可执行"));
    assert!(!list.contains("冻结研究"));
    let all = f.ok(&["list", "--include-frozen"]);
    assert!(all.contains("冻结研究"), "{all}");
    let json: serde_json::Value = serde_json::from_str(&f.ok(&["next", "--json"])).unwrap();
    assert_eq!(json["implementer"]["task"], "01");
}

#[test]
fn show_files_hides_lockfiles_and_lines_slices_a_file() {
    let f = Fixture::new();
    f.schema_append("show_exclude: [\"Cargo.lock\"]\n");
    f.ok(&["new", "task", "--section", "perf", "--title", "任务"]);
    f.ok(&["batch", "start", "01"]);
    f.ok(&["role", "join", "01", "reviewer"]);
    f.ok(&["role", "join", "01", "implementer"]);
    f.ok(&["role", "join", "01", "explorer"]);
    f.write("src/a.rs", "line1\nline2\nline3\n");
    f.write("Cargo.lock", "noise\n");
    f.git(&["add", "-A"]);
    f.git(&["commit", "-qm", "feat: add"]);
    f.ok(&["batch", "end", "01"]);

    let files = f.ok(&["show", "01", "--files"]);
    assert!(files.contains("src/a.rs"));
    assert!(!files.contains("Cargo.lock"));
    let all = f.ok(&["show", "01", "--files", "--all-files"]);
    assert!(all.contains("Cargo.lock"));

    let sliced = f.ok(&["show", "01", "--file", "src/a.rs", "--lines", "2:3"]);
    assert_eq!(sliced, "line2\nline3\n");

    let diff = f.ok(&["show", "01"]);
    assert!(diff.contains("+line1"));
    assert!(!diff.contains("noise"));

    let json: serde_json::Value =
        serde_json::from_str(&f.ok(&["show", "01", "--files", "--json"])).unwrap();
    assert_eq!(json["files"][0]["path"], "src/a.rs");
    let json: serde_json::Value =
        serde_json::from_str(&f.ok(&["commits", "01", "--json"])).unwrap();
    assert_eq!(json["commits"][0]["subject"], "feat: add");
}

#[test]
fn show_and_commits_fall_back_to_the_archived_ledger() {
    let f = Fixture::new();
    f.ok(&["new", "task", "--section", "perf", "--title", "任务"]);
    full_batch(&f, "01", "main");
    f.write("src/archived.rs", "archived\n");
    f.ok(&["set", "task", "01", "--state", "done"]);
    f.git(&["add", "-A"]);
    f.git(&["commit", "-qm", "feat: archived work"]);
    f.ok(&["batch", "end", "01"]);
    f.git(&["add", "-A"]);
    f.git(&["commit", "-qm", "chore: close 01"]);
    // `archive` keeps the current entry; move the pointer to a new task first.
    f.ok(&["new", "task", "--section", "perf", "--title", "下一个"]);
    f.ok(&["batch", "start", "02"]);
    f.ok(&["archive", "--keep-recent", "0"]);

    let state = f.read(".w1mer/STATE.json");
    assert!(!state.contains("\"01\""), "task was not archived: {state}");
    let files = f.ok(&["show", "01", "--files"]);
    assert!(files.contains("src/archived.rs"), "{files}");
    let commits = f.ok(&["commits", "01"]);
    assert!(commits.contains("archived work"), "{commits}");
}

#[test]
fn show_exclude_matches_paths_with_spaces() {
    let f = Fixture::new();
    f.schema_append("show_exclude: [\"my data.lock\"]\n");
    f.ok(&["new", "task", "--section", "perf", "--title", "任务"]);
    full_batch(&f, "01", "main");
    f.write("src/ok.rs", "ok\n");
    f.write("my data.lock", "noise\n");
    f.git(&["add", "-A"]);
    f.git(&["commit", "-qm", "feat: add"]);
    f.ok(&["batch", "end", "01"]);

    let files = f.ok(&["show", "01", "--files"]);
    assert!(files.contains("src/ok.rs"));
    assert!(!files.contains("my data.lock"), "{files}");

    let diff = f.ok(&["show", "01"]);
    assert!(diff.contains("+ok"));
    assert!(!diff.contains("noise"), "{diff}");

    let stat = f.ok(&["show", "01", "--stat"]);
    assert!(!stat.contains("my data.lock"), "{stat}");

    let all = f.ok(&["show", "01", "--all-files"]);
    assert!(all.contains("my data.lock"), "{all}");
}

#[test]
fn archive_keeps_ids_monotonic() {
    let f = Fixture::new();
    f.ok(&["new", "task", "--section", "perf", "--title", "一"]);
    f.ok(&["new", "task", "--section", "perf", "--title", "二"]);
    f.ok(&["set", "task", "01", "--state", "done"]);
    let out = f.ok(&["archive", "--keep-recent", "0"]);
    assert!(out.contains("archived 1 task tree"), "{out}");
    // The closed tree moved to the archive; the open task stayed.
    assert!(!f.exists(".w1mer/tasks/01"));
    assert!(f.exists(".w1mer/tasks_archive/01/task.toml"));
    assert!(f.exists(".w1mer/tasks/02/task.toml"));
    // The next id must not collide with the archived one.
    f.ok(&["new", "task", "--section", "perf", "--title", "三"]);
    assert!(f.exists(".w1mer/tasks/03/task.toml"));
    // Dry run reports without writing.
    let out = f.ok(&["archive", "--dry-run"]);
    assert!(out.starts_with("would archive"));
}

#[test]
fn migrate_and_archive_handle_a_crlf_roadmap() {
    let f = Fixture::new();
    // A legacy CRLF table: migrate must parse it into the task tree.
    let table =
        "<!-- w1mer:task:perf -->\n| 01 | 一 | — | done | 0 | |\n| 02 | 二 | — | todo | 0 | |\n";
    f.write(".w1mer/ROADMAP.md", &table.replace('\n', "\r\n"));

    f.ok(&["roadmap", "migrate"]);
    f.ok(&["archive", "--keep-recent", "0"]);
    assert!(f.exists(".w1mer/tasks_archive/01/task.toml"));
    assert!(!f.exists(".w1mer/tasks/01"));
    assert!(f.exists(".w1mer/tasks/02/task.toml"));
}

#[test]
fn set_task_reports_a_section_move_from_the_command_layer() {
    let f = Fixture::new();
    f.ok(&["new", "task", "--section", "perf", "--title", "移动我"]);
    let out = f.ok(&["set", "task", "01", "--section", "bug"]);
    assert!(out.contains("task 01: moved perf -> bug"), "{out}");
    // Staying in the same section stays quiet.
    let out = f.ok(&["set", "task", "01", "--section", "bug", "--state", "done"]);
    assert!(!out.contains("moved"), "{out}");
    let task_file = f.read(".w1mer/tasks/01/task.toml");
    assert!(task_file.contains("section = \"bug\""), "{task_file}");
    assert!(task_file.contains("state = \"done\""), "{task_file}");
    assert!(task_file.contains("移动我"), "{task_file}");
}

#[test]
fn set_task_closes_finished_ancestors() {
    let f = Fixture::new();
    f.ok(&["new", "task", "--section", "perf", "--title", "父"]);
    f.ok(&["new", "task", "--parent", "01", "--title", "子一"]);
    f.ok(&["new", "task", "--parent", "01", "--title", "子二"]);

    f.ok(&["set", "task", "01.1", "--state", "done"]);
    let parent = f.read(".w1mer/tasks/01/task.toml");
    assert!(parent.contains("state = \"todo\""), "{parent}");

    let out = f.ok(&["set", "task", "01.2", "--state", "done"]);
    assert!(out.contains("auto-closed 01 -> done"), "{out}");
    let parent = f.read(".w1mer/tasks/01/task.toml");
    assert!(parent.contains("state = \"done\""), "{parent}");
    assert!(parent.contains("all subtasks closed"), "{parent}");
}

#[test]
fn auto_close_walks_nested_epics_and_uses_reviewed() {
    let f = Fixture::new();
    f.ok(&["new", "task", "--section", "perf", "--title", "顶层"]);
    f.ok(&["new", "task", "--parent", "01", "--title", "中层"]);
    f.ok(&["new", "task", "--parent", "01.1", "--title", "叶子"]);
    let out = f.ok(&["set", "task", "01.1.1", "--state", "reviewed"]);
    assert!(out.contains("auto-closed 01.1 -> reviewed"), "{out}");
    assert!(out.contains("auto-closed 01 -> reviewed"), "{out}");
    let root = f.read(".w1mer/tasks/01/task.toml");
    assert!(root.contains("state = \"reviewed\""), "{root}");
    let mid = f.read(".w1mer/tasks/01/1/task.toml");
    assert!(mid.contains("state = \"reviewed\""), "{mid}");
}

#[test]
fn reopening_a_child_reopens_closed_ancestors() {
    let f = Fixture::new();
    f.ok(&["new", "task", "--section", "perf", "--title", "父"]);
    f.ok(&["new", "task", "--parent", "01", "--title", "子"]);
    f.ok(&["set", "task", "01.1", "--state", "done"]);
    let out = f.ok(&["set", "task", "01.1", "--state", "issue"]);
    assert!(out.contains("reopened 01 -> todo"), "{out}");
    let parent = f.read(".w1mer/tasks/01/task.toml");
    assert!(parent.contains("state = \"todo\""), "{parent}");
    assert!(parent.contains("parent reopened"), "{parent}");
}

#[test]
fn reopening_walks_past_skipped_and_open_ancestors() {
    let f = Fixture::new();
    f.ok(&["new", "task", "--section", "perf", "--title", "顶层"]);
    // Close the root, then create a leaf under a level that does not exist
    // (01.1 was never created). The walk must skip the gap to reopen 01.
    f.ok(&["set", "task", "01", "--state", "done", "--no-auto-close"]);
    f.ok(&["new", "task", "--parent", "01.1", "--title", "叶子"]);
    assert!(f.exists(".w1mer/tasks/01/1/1/task.toml"));
    assert!(f
        .read(".w1mer/tasks/01/task.toml")
        .contains("state = \"done\""));

    f.ok(&["doctor", "--fix"]);
    let parent = f.read(".w1mer/tasks/01/task.toml");
    assert!(parent.contains("state = \"todo\""), "{parent}");
}

#[test]
fn no_auto_close_keeps_the_parent_open() {
    let f = Fixture::new();
    f.ok(&["new", "task", "--section", "perf", "--title", "父"]);
    f.ok(&["new", "task", "--parent", "01", "--title", "子"]);
    f.ok(&["set", "task", "01.1", "--state", "done", "--no-auto-close"]);
    let parent = f.read(".w1mer/tasks/01/task.toml");
    assert!(parent.contains("state = \"todo\""), "{parent}");
}

#[test]
fn adopt_all_keeps_free_canonical_ids_and_skips_referenced() {
    let f = Fixture::new();
    // ROADMAP Doc cell points at legacy/c.md
    f.ok(&[
        "new",
        "task",
        "--section",
        "perf",
        "--title",
        "任务",
        "--doc",
        "legacy/c.md",
    ]);
    f.write(".w1mer/detail/legacy/a.md", "---\ntitle: 甲\n---\n# 甲\n");
    f.write(
        ".w1mer/detail/legacy/b.md",
        "---\nid: 07\ntitle: 乙\nstate: active\n---\n# 乙\n",
    );
    f.write(".w1mer/detail/legacy/c.md", "---\ntitle: 丙\n---\n# 丙\n");

    let dry = f.ok(&[
        "adopt",
        "detail",
        ".w1mer/detail/legacy",
        "--all",
        "--dry-run",
    ]);
    assert!(dry.contains("adopt detail/legacy/a.md"), "{dry}");
    assert!(
        dry.contains("skip (referenced) detail/legacy/c.md"),
        "{dry}"
    );
    assert!(
        f.exists(".w1mer/detail/legacy/a.md"),
        "dry run moved a file"
    );
    assert!(!f.exists(".w1mer/detail/01.md"));

    let out = f.ok(&["adopt", "detail", ".w1mer/detail/legacy", "--all"]);
    assert!(
        out.contains("2 adopted (1 kept id, 0 state reset)"),
        "{out}"
    );
    assert!(out.contains("1 referenced"), "{out}");
    assert!(f.exists(".w1mer/detail/01.md"));
    assert!(f.exists(".w1mer/detail/07.md"));
    assert!(
        f.exists(".w1mer/detail/legacy/c.md"),
        "referenced file was moved"
    );
    // Second run is a no-op: both are indexed now.
    let again = f.ok(&["adopt", "detail", ".w1mer/detail/legacy", "--all"]);
    assert!(again.contains("0 adopted"), "{again}");

    // Forcing referenced files adopts them and the Doc link then breaks.
    let forced = f.ok(&[
        "adopt",
        "detail",
        ".w1mer/detail/legacy",
        "--all",
        "--include-referenced",
    ]);
    assert!(forced.contains("1 adopted"), "{forced}");
}

#[test]
fn doctor_aggregates_and_verbose_expands() {
    let f = Fixture::new();
    f.ok(&[
        "new",
        "task",
        "--section",
        "perf",
        "--title",
        "标签任务",
        "--doc",
        "B166",
    ]);
    let compact = f.ok(&["doctor"]);
    assert!(compact.contains("no usable detail card"), "{compact}");
    assert!(compact.contains("1 label"), "{compact}");
    assert!(compact.contains("0 error(s)"));
    let verbose = f.ok(&["doctor", "--verbose"]);
    assert!(verbose.contains("doc is a label"), "{verbose}");
}

#[test]
fn doctor_flags_review_mismatch_and_duplicate_orientation_maps() {
    let f = Fixture::new();
    f.ok(&["new", "task", "--section", "perf", "--title", "任务"]);
    f.ok(&["set", "task", "01", "--state", "reviewed"]);
    f.write(
        ".w1mer/review/R_01.md",
        "---\nid: R_01\ntitle: review\nstate: issues\n---\n",
    );
    f.write(".w1mer/codebase/ARCH_MAP.md", "# map\n");
    f.write(".w1mer/codebase/ORIENT.md", "# orient\n");
    let out = f.ok(&["doctor"]);
    assert!(out.contains("task/review state mismatch"), "{out}");
    assert!(
        out.contains("both codebase/ARCH_MAP.md and codebase/ORIENT.md exist"),
        "{out}"
    );
    assert!(!out.contains("budget 120"), "{out}");
    let verbose = f.ok(&["doctor", "--verbose"]);
    assert!(
        verbose.contains("reviewed but review state is issues"),
        "{verbose}"
    );
}

#[test]
fn doctor_derives_review_state_from_a_task_side_verdict() {
    let f = Fixture::new();
    f.ok(&["new", "task", "--section", "perf", "--title", "任务"]);
    f.ok(&["new", "review", "--parent", "01"]);
    // The current skeleton has no frontmatter; the reviewer fills the verdict.
    f.write(
        ".w1mer/tasks/01/review.md",
        "<!-- review.md -->\n\n## 判定\n\npass\n\n## 问题清单\n\n无\n\n## 证据\n\n探针\n",
    );
    f.ok(&["set", "task", "01", "--state", "reviewed"]);

    let compact = f.ok(&["doctor"]);
    assert!(!compact.contains("task/review state mismatch"), "{compact}");
    let verbose = f.ok(&["doctor", "--verbose"]);
    assert!(!verbose.contains("review/task mismatch"), "{verbose}");
    assert!(!verbose.contains("tasks/01/review.md"), "{verbose}");
}

#[test]
fn doctor_flags_task_side_issue_verdict_against_a_todo_task() {
    let f = Fixture::new();
    f.ok(&["new", "task", "--section", "perf", "--title", "任务"]);
    f.ok(&["new", "review", "--parent", "01"]);
    f.write(
        ".w1mer/tasks/01/review.md",
        "## 判定\n\n`ISSUE`\n\n## 问题清单\n\n- P1 | a.rs:f | 问题\n\n## 证据\n\n探针\n",
    );

    let compact = f.ok(&["doctor"]);
    assert!(
        compact.contains("1 task/review state mismatch(es)"),
        "{compact}"
    );
    let verbose = f.ok(&["doctor", "--verbose"]);
    assert!(
        verbose.contains("review/task mismatch — 01: review state is issues but task is todo"),
        "{verbose}"
    );
}

#[test]
fn doctor_treats_an_unfilled_task_side_review_template_as_unfinished() {
    let f = Fixture::new();
    f.ok(&["new", "task", "--section", "perf", "--title", "任务"]);
    f.ok(&["new", "review", "--parent", "01"]);
    f.ok(&["set", "task", "01", "--state", "reviewed"]);

    let compact = f.ok(&["doctor"]);
    assert!(
        compact.contains("1 task/review state mismatch(es)"),
        "{compact}"
    );
    let verbose = f.ok(&["doctor", "--verbose"]);
    assert!(
        verbose
            .contains("review/task mismatch — 01: reviewed but tasks/01/review.md has no ## 判定 verdict (unfinished)"),
        "{verbose}"
    );
}

#[test]
fn doctor_keeps_legacy_frontmatter_review_state_behavior() {
    let f = Fixture::new();
    f.ok(&["new", "task", "--section", "perf", "--title", "任务"]);
    f.write(
        ".w1mer/review/R_01.md",
        "---\nid: R_01\ntitle: review\nstate: ok\n---\n",
    );
    f.ok(&["set", "task", "01", "--state", "reviewed"]);
    let verbose = f.ok(&["doctor", "--verbose"]);
    assert!(!verbose.contains("review/task mismatch"), "{verbose}");

    f.write(
        ".w1mer/review/R_01.md",
        "---\nid: R_01\ntitle: review\nstate: issues\n---\n",
    );
    let verbose = f.ok(&["doctor", "--verbose"]);
    assert!(
        verbose.contains("reviewed but review state is issues"),
        "{verbose}"
    );

    f.ok(&["set", "task", "01", "--state", "issue"]);
    let verbose = f.ok(&["doctor", "--verbose"]);
    assert!(!verbose.contains("review/task mismatch"), "{verbose}");
}

#[test]
fn install_supports_project_dir_and_dry_run() {
    let f = Fixture::new();
    let dry = f.ok(&[
        "install",
        "--host",
        "claude-code",
        "--dir",
        "agents",
        "--no-cli",
        "--dry-run",
    ]);
    assert!(dry.contains("would create"), "{dry}");
    assert!(!f.exists("agents/w1mer-reviewer.md"));

    f.ok(&[
        "install",
        "--host",
        "claude-code",
        "--dir",
        "agents",
        "--no-cli",
    ]);
    assert!(f.exists("agents/w1mer-reviewer.md"));
    let again = f.ok(&[
        "install",
        "--host",
        "claude-code",
        "--dir",
        "agents",
        "--no-cli",
        "--dry-run",
    ]);
    assert!(again.contains("0 agent(s)"), "{again}");
    assert!(again.contains("5 unchanged"), "{again}");
}

#[test]
fn install_registers_mcp_and_preserves_existing_configs() {
    let f = Fixture::new();
    let home = tempfile::tempdir().unwrap();
    // Pre-existing user configs: every key must survive the registration.
    std::fs::create_dir_all(home.path().join(".config/opencode")).unwrap();
    std::fs::write(
        home.path().join(".config/opencode/opencode.json"),
        r#"{"theme":"x","mcp":{"other":{"type":"local","command":["other"]},"w1mer":{"type":"local","command":["w1mer","mcp"]}}}"#,
    )
    .unwrap();
    std::fs::create_dir_all(home.path().join(".codex")).unwrap();
    std::fs::write(
        home.path().join(".codex/config.toml"),
        "# keep me\n[model]\nfoo = 1\n",
    )
    .unwrap();
    // claude-code reads the project-scoped .mcp.json in the cwd.
    f.write(
        ".mcp.json",
        r#"{"mcpServers":{"existing":{"command":"x"}}}"#,
    );

    let install = |extra: &[&str]| {
        let out = f
            .cmd()
            .env("HOME", home.path())
            .args(["install", "--host", "all", "--no-cli"])
            .args(extra)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).to_string()
    };

    // Dry run previews the registration without writing.
    let dry = install(&["--dry-run"]);
    assert!(dry.contains("would register mcp 'w1mer'"), "{dry}");
    assert_eq!(
        dry.matches("would register mcp 'w1mer'").count(),
        3,
        "{dry}"
    );

    let out = install(&[]);
    assert_eq!(out.matches("registered mcp 'w1mer'").count(), 3, "{out}");

    // opencode: the w1mer entry joins the existing mcp section; old keys stay.
    let oc: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(home.path().join(".config/opencode/opencode.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(oc["theme"], "x");
    assert_eq!(oc["mcp"]["other"]["command"], serde_json::json!(["other"]));
    // The stale flat-layout entry migrates out of the mcp top level.
    assert!(oc["mcp"].get("w1mer").is_none());
    let w1mer_cmd = oc["mcp"]["servers"]["w1mer"]["command"].clone();
    assert_eq!(w1mer_cmd[1], serde_json::json!("mcp"));
    assert!(w1mer_cmd[0].as_str().unwrap().contains("w1mer"));
    assert_eq!(oc["mcp"]["servers"]["w1mer"]["type"], "local");

    // claude-code: the project .mcp.json keeps its existing server.
    let mc: serde_json::Value = serde_json::from_str(&f.read(".mcp.json")).unwrap();
    assert_eq!(mc["mcpServers"]["existing"]["command"], "x");
    assert!(mc["mcpServers"]["w1mer"]["command"]
        .as_str()
        .unwrap()
        .contains("w1mer"));
    assert_eq!(
        mc["mcpServers"]["w1mer"]["args"],
        serde_json::json!(["mcp"])
    );

    // codex: the TOML section is added; the old lines survive.
    let toml_text = std::fs::read_to_string(home.path().join(".codex/config.toml")).unwrap();
    assert!(toml_text.contains("# keep me"), "{toml_text}");
    assert!(toml_text.contains("[model]"), "{toml_text}");
    assert!(toml_text.contains("[mcp_servers.w1mer]"), "{toml_text}");
    assert!(toml_text.contains("args = [\"mcp\"]"), "{toml_text}");

    // Idempotent: a second install changes nothing.
    let before = (
        std::fs::read_to_string(home.path().join(".config/opencode/opencode.json")).unwrap(),
        std::fs::read_to_string(home.path().join(".codex/config.toml")).unwrap(),
        f.read(".mcp.json"),
    );
    let again = install(&[]);
    assert_eq!(again.matches("already registered").count(), 3, "{again}");
    let after = (
        std::fs::read_to_string(home.path().join(".config/opencode/opencode.json")).unwrap(),
        std::fs::read_to_string(home.path().join(".codex/config.toml")).unwrap(),
        f.read(".mcp.json"),
    );
    assert_eq!(before, after, "a repeated install rewrote the configs");

    // --list shows the MCP targets too.
    let list = install(&["--list"]);
    assert!(list.contains("mcp server config"), "{list}");
}

#[test]
fn doctor_flags_closed_parent_with_open_child() {
    let f = Fixture::new();
    f.ok(&["new", "task", "--section", "perf", "--title", "父"]);
    f.ok(&["new", "task", "--parent", "01", "--title", "子"]);
    f.ok(&["set", "task", "01", "--state", "done", "--no-auto-close"]);
    let out = f.ok(&["doctor", "--verbose"]);
    assert!(
        out.contains("parent 01 is closed but has open descendants"),
        "{out}"
    );
}

#[test]
fn doctor_fix_repairs_parent_contradictions_and_rebuilds_the_graph() {
    let f = Fixture::new();
    // Tree 1: closed parent with an open child.
    f.ok(&["new", "task", "--section", "perf", "--title", "父一"]);
    f.ok(&["new", "task", "--parent", "01", "--title", "子一"]);
    f.ok(&["set", "task", "01", "--state", "done", "--no-auto-close"]);
    // Tree 2: open parent whose only child is already closed.
    f.ok(&["new", "task", "--section", "perf", "--title", "父二"]);
    f.ok(&["new", "task", "--parent", "02", "--title", "子二"]);
    f.ok(&["set", "task", "02.1", "--state", "done", "--no-auto-close"]);
    // `new` does not rebuild the graph, so it stays stale until `doctor --fix`.
    f.ok(&["new", "detail", "--parent", "01", "--title", "方案"]);
    assert!(
        !f.exists(".w1mer/doc_graph.json"),
        "fixture graph should not exist yet"
    );

    let before = f.ok(&["doctor", "--verbose"]);
    assert!(
        before.contains("parent 01 is closed but has open descendants"),
        "{before}"
    );
    assert!(
        before.contains("parent 02 is open but all descendants are closed"),
        "{before}"
    );

    let fixed = f.ok(&["doctor", "--fix"]);
    assert!(fixed.contains("repaired 2 parent/child"), "{fixed}");

    let t01 = f.read(".w1mer/tasks/01/task.toml");
    assert!(t01.contains("state = \"todo\""), "{t01}");
    assert!(t01.contains("detail/01.md"), "{t01}");
    let t02 = f.read(".w1mer/tasks/02/task.toml");
    assert!(t02.contains("state = \"done\""), "{t02}");
    assert!(
        f.read(".w1mer/doc_graph.json").contains("detail/01.md"),
        "doctor --fix did not rebuild doc_graph.json"
    );

    let after = f.ok(&["doctor", "--verbose"]);
    assert!(
        !after.contains("is closed but has open descendants"),
        "{after}"
    );
    assert!(
        !after.contains("is open but all descendants are closed"),
        "{after}"
    );
    // JSON mode stays machine-readable (build progress is suppressed).
    let json = f.ok(&["doctor", "--fix", "--json"]);
    let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert!(parsed["warnings"].is_array(), "{json}");
}

#[test]
fn doctor_fix_closes_zombie_state_entries() {
    let f = Fixture::new();
    f.ok(&["new", "task", "--section", "perf", "--title", "任务"]);
    f.ok(&["batch", "start", "01"]);

    // Manufacture a zombie: a non-current task with no end. `batch-end`
    // refuses it and agents may not hand-edit STATE.json, so only doctor --fix
    // can close it.
    let mut state: serde_json::Value = serde_json::from_str(&f.read(".w1mer/STATE.json")).unwrap();
    state["tasks"]["99"] = serde_json::json!({
        "type": "main",
        "base": "deadbeef",
        "roles": {"reviewer": {"joined": true, "at": "x"}},
    });
    f.write(
        ".w1mer/STATE.json",
        &serde_json::to_string_pretty(&state).unwrap(),
    );

    let before = f.ok(&["doctor"]);
    assert!(
        before.contains("1 unclosed non-current entry: 99"),
        "{before}"
    );

    let fixed = f.ok(&["doctor", "--fix"]);
    assert!(
        fixed.contains("closed 1 unclosed non-current STATE.json entry"),
        "{fixed}"
    );

    let after = f.ok(&["doctor"]);
    assert!(!after.contains("unclosed non-current"), "{after}");

    let repaired: serde_json::Value = serde_json::from_str(&f.read(".w1mer/STATE.json")).unwrap();
    assert!(
        repaired["tasks"]["99"]["end"].as_str().is_some(),
        "zombie end was not set: {repaired}"
    );
    assert_eq!(
        repaired["tasks"]["99"]["delivered_by"].as_str(),
        Some("incomplete")
    );
}

#[test]
fn delta_command_appends_and_dedupes() {
    let f = Fixture::new();
    f.ok(&["delta", "-m", "gc", "contract moved"]);
    let changes = f.read(".w1mer/CHANGES.md");
    assert!(changes.contains("- [gc] contract moved"), "{changes}");
    assert!(!changes.contains("- (empty)"), "{changes}");
    f.ok(&["delta", "-m", "gc", "contract moved"]);
    let again = f.read(".w1mer/CHANGES.md");
    assert_eq!(again.matches("contract moved").count(), 1, "{again}");
}

#[test]
fn sync_clears_deltas_after_applying() {
    let f = Fixture::new();
    f.write(
        ".w1mer/codebase/oxide_x.md",
        "# oxide_x\n\n## Contracts\n\nold\n",
    );
    // Register the module so `sync` can resolve the tag.
    let idx = f.read(".w1mer/codebase/INDEX.md");
    let patched = format!("{}\n| oxide_x | oxide_x.md | - | test |\n", idx.trim_end());
    std::fs::write(f.path().join(".w1mer/codebase/INDEX.md"), patched).unwrap();
    f.write(
        ".w1mer/CHANGES.md",
        "---\nid: CHANGES\ntitle: changes\nstate: active\n---\n\n# Recent Changes\n\n## Deltas\n\n- [oxide_x] contract moved\n\n## Notes\n\nkeep me\n",
    );
    let dry = f.ok(&["sync"]);
    assert!(dry.contains("-> oxide_x.md"));
    assert!(dry.contains("contract moved"));
    f.ok(&["sync", "--apply"]);
    let changes = f.read(".w1mer/CHANGES.md");
    assert!(!changes.contains("contract moved"), "{changes}");
    assert!(changes.contains("- (empty)"));
    assert!(changes.contains("keep me"));
    let doc = f.read(".w1mer/codebase/oxide_x.md");
    assert!(doc.contains("## Compact"));
    let idx = f.read(".w1mer/codebase/INDEX.md");
    assert!(idx.contains("| oxide_x | oxide_x.md |"), "{idx}");
    assert!(!idx.contains("| oxide_x | oxide_x.md | - |"), "{idx}");
    // A second apply is a no-op, not a duplicate merge.
    let again = f.ok(&["sync", "--apply"]);
    assert!(again.contains("no deltas"));
}

#[test]
fn sync_apply_preflight_does_not_mutate_valid_modules() {
    let f = Fixture::new();
    f.write(".w1mer/codebase/good.md", "# good\n\n## Contracts\n\nold\n");
    // `gone` is registered in INDEX.md but has no module doc on disk.
    let idx = f.read(".w1mer/codebase/INDEX.md");
    let patched = format!(
        "{}\n| good | good.md | - | test |\n| gone | gone.md | - | test |\n",
        idx.trim_end()
    );
    std::fs::write(f.path().join(".w1mer/codebase/INDEX.md"), patched).unwrap();
    f.write(
        ".w1mer/CHANGES.md",
        "---\nid: CHANGES\ntitle: changes\nstate: active\n---\n\n# Recent Changes\n\n## Deltas\n\n- [good] first delta\n- [gone] second delta\n\n## Notes\n\nkeep me\n",
    );

    let err = f.fail(&["sync", "--apply"]);
    assert!(err.contains("gone.md missing"), "{err}");
    let doc = f.read(".w1mer/codebase/good.md");
    assert!(
        !doc.contains("## Compact"),
        "valid module was mutated:\n{doc}"
    );
    let changes = f.read(".w1mer/CHANGES.md");
    assert!(changes.contains("- [good] first delta"), "{changes}");
    assert!(changes.contains("- [gone] second delta"), "{changes}");
    assert!(!changes.contains("- (empty)"), "{changes}");
}

#[test]
fn concurrency_lock_keeps_parallel_writers_from_losing_rows() {
    let f = Fixture::new();
    let bin = assert_cmd::cargo::cargo_bin("w1mer");
    let mut children = Vec::new();
    for i in 0..12 {
        let mut c = std::process::Command::new(&bin);
        c.current_dir(f.path())
            .args([
                "new",
                "task",
                "--section",
                "perf",
                "--title",
                &format!("并发{i}"),
            ])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        children.push(c.spawn().unwrap());
    }
    for mut c in children {
        assert!(c.wait().unwrap().success());
    }
    // Each writer landed its own task file under the lock.
    let mut files = 0usize;
    for i in 1..=12 {
        let path = f.path().join(format!(".w1mer/tasks/{i:02}/task.toml"));
        if path.exists() {
            files += 1;
        }
    }
    assert_eq!(files, 12, "lost tasks under concurrency");
}

#[test]
fn unknown_type_and_bad_ids_fail_cleanly() {
    let f = Fixture::new();
    let err = f.fail(&["new", "nope"]);
    assert!(err.contains("unknown type"), "{err}");
    let err = f.fail(&["set", "nope", "01", "--state", "x"]);
    assert!(err.contains("unknown type"), "{err}");
    let err = f.fail(&["show", "99"]);
    assert!(err.contains("not in STATE.json"), "{err}");
}

fn set_exec(p: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    #[cfg(not(unix))]
    {
        let _ = p;
    }
}

/// `target/` must stay untracked-and-ignored so the dirty check at a batch
/// boundary does not see the fake build tree.
fn gitignore_target(f: &Fixture) {
    f.write(".gitignore", "target/\n");
    f.git(&["add", ".gitignore"]);
    f.git(&["commit", "-qm", "chore: ignore target"]);
}

/// A destination outside the project (an in-repo `artifacts/` would dirty
/// the tree at the next batch boundary), with Windows-friendly YAML paths.
fn artifact_dest() -> (tempfile::TempDir, String) {
    let t = tempfile::tempdir().unwrap();
    let p = t.path().join("gen");
    let shown = p.display().to_string().replace('\\', "/");
    (t, shown)
}

#[test]
fn artifact_init_writes_registry_and_refuses_twice() {
    let f = Fixture::new();
    f.ok(&["artifact-init"]);
    assert!(f.exists(".w1mer/artifact_registry.yaml"));
    let text = f.read(".w1mer/artifact_registry.yaml");
    assert!(text.contains("rules:"), "{text}");
    f.fail(&["artifact-init"]);
}

#[test]
fn batch_start_copies_artifacts_and_replaces_previous_generation() {
    let f = Fixture::new();
    gitignore_target(&f);
    let (_keep, dest) = artifact_dest();
    f.write(
        ".w1mer/artifact_registry.yaml",
        &format!(
            "version: 1\nrules:\n  - src: \"target/debug/deps\"\n    executable_only: true\n    dest: {dest}\n"
        ),
    );

    // Fake target tree: executable test binary + non-executable noise.
    let exe = if cfg!(unix) {
        "oxide_test-aaa"
    } else {
        "oxide_test-aaa.exe"
    };
    f.write(&format!("target/debug/deps/{exe}"), "binary");
    set_exec(&f.path().join("target/debug/deps").join(exe));
    f.write("target/debug/deps/oxide_test-aaa.d", "deps");

    full_batch(&f, "01", "main");
    let dest = Path::new(&dest);
    assert!(dest.join("target/debug/deps").join(exe).exists());
    assert!(
        !dest.join("target/debug/deps/oxide_test-aaa.d").exists(),
        "executable_only must drop the .d file"
    );

    // The next batch replaces the generation: disk holds exactly one.
    let exe2 = if cfg!(unix) {
        "oxide_test-bbb"
    } else {
        "oxide_test-bbb.exe"
    };
    std::fs::remove_file(f.path().join("target/debug/deps").join(exe)).unwrap();
    f.write(&format!("target/debug/deps/{exe2}"), "binary");
    set_exec(&f.path().join("target/debug/deps").join(exe2));
    f.ok(&["batch", "start", "02"]);
    assert!(
        !dest.join("target/debug/deps").join(exe).exists(),
        "the previous generation survived"
    );
    assert!(dest.join("target/debug/deps").join(exe2).exists());
}

#[test]
fn on_empty_keep_previous_and_wipe() {
    let f = Fixture::new();
    let (_keep1, dest1) = artifact_dest();
    let (_keep2, dest2) = artifact_dest();
    f.write(
        ".w1mer/artifact_registry.yaml",
        &format!(
            "version: 1\nrules:\n  - src: \"target/empty/deps\"\n    dest: {dest1}\n  - src: \"target/empty/deps\"\n    on_empty: wipe\n    dest: {dest2}\n"
        ),
    );
    // Both destinations already hold a previous generation.
    std::fs::create_dir_all(Path::new(&dest1)).unwrap();
    std::fs::write(Path::new(&dest1).join("sentinel"), "keep").unwrap();
    std::fs::create_dir_all(Path::new(&dest2)).unwrap();
    std::fs::write(Path::new(&dest2).join("stale"), "gone").unwrap();

    f.ok(&["batch", "start", "01"]);
    assert!(
        Path::new(&dest1).join("sentinel").exists(),
        "keep-previous must keep the previous generation"
    );
    assert!(
        Path::new(&dest2).exists(),
        "wipe removed the directory itself"
    );
    assert!(
        std::fs::read_dir(Path::new(&dest2))
            .unwrap()
            .next()
            .is_none(),
        "wipe must empty the destination"
    );
}

#[test]
fn artifact_copy_is_idempotent_per_batch() {
    let f = Fixture::new();
    gitignore_target(&f);
    let (_keep, dest) = artifact_dest();
    f.write(
        ".w1mer/artifact_registry.yaml",
        &format!(
            "version: 1\nrules:\n  - src: \"target/debug/deps\"\n    executable_only: true\n    dest: {dest}\n"
        ),
    );
    let dest = Path::new(&dest);

    // `ensure` on a task that never had a batch-start copies once.
    f.write("target/debug/deps/gen1", "binary");
    set_exec(&f.path().join("target/debug/deps/gen1"));
    f.ok(&["batch", "ensure", "01"]);
    assert!(dest.join("target/debug/deps/gen1").exists());

    // Re-entering the same batch must not copy again.
    f.write("target/debug/deps/gen2", "binary");
    set_exec(&f.path().join("target/debug/deps/gen2"));
    f.ok(&["batch", "ensure", "01"]);
    assert!(
        !dest.join("target/debug/deps/gen2").exists(),
        "ensure re-copied the artifacts"
    );

    // A fresh batch stages the new generation.
    full_batch(&f, "01", "main");
    std::fs::remove_file(f.path().join("target/debug/deps/gen1")).unwrap();
    f.ok(&["batch", "start", "02"]);
    assert!(dest.join("target/debug/deps/gen2").exists());
    assert!(!dest.join("target/debug/deps/gen1").exists());
}

#[test]
fn doctor_warns_on_broken_registry_without_failing() {
    let f = Fixture::new();
    f.write(".w1mer/artifact_registry.yaml", "rules: [oops\n");
    // Warnings never fail doctor: exit stays 0.
    let out = f.ok(&["doctor"]);
    assert!(out.contains("artifact_registry.yaml"), "{out}");
    assert!(out.contains("does not parse"), "{out}");

    // Unknown keys warn too, but a valid rule set still parses.
    let (_keep, dest) = artifact_dest();
    f.write(
        ".w1mer/artifact_registry.yaml",
        &format!("version: 1\nfuture_key: 1\nrules:\n  - src: \"target/x\"\n    dest: {dest}\n"),
    );
    let out = f.ok(&["doctor"]);
    assert!(out.contains("future_key"), "{out}");
}

#[test]
fn snapshot_checks_out_end_commit_and_prunes_closed_tasks() {
    let f = Fixture::new();
    f.write("src.txt", "v1");
    f.git(&["add", "-A"]);
    f.git(&["commit", "-qm", "feat: v1"]);
    full_batch(&f, "01", "main");
    f.write("src.txt", "v2");
    f.git(&["add", "-A"]);
    f.git(&["commit", "-qm", "feat: v2"]);
    f.ok(&["batch", "end", "01"]);

    let out = f.ok(&["snapshot", "01"]);
    let path = out.trim().to_string();
    assert!(path.ends_with(".w1mer/snapshots/01"), "{path}");
    assert_eq!(f.read(".w1mer/snapshots/01/src.txt"), "v2");

    // Idempotent: same commit checked out → same path, no error.
    let again = f.ok(&["snapshot", "01"]);
    assert_eq!(again.trim(), path);

    // A worktree at the wrong commit is rebuilt at the end commit.
    let base = String::from_utf8_lossy(
        &std::process::Command::new("git")
            .args(["rev-parse", "HEAD~1"])
            .current_dir(f.path())
            .output()
            .unwrap()
            .stdout,
    )
    .trim()
    .to_string();
    let st = std::process::Command::new("git")
        .args(["checkout", "--detach", "--quiet", &base])
        .current_dir(f.path().join(".w1mer/snapshots/01"))
        .status()
        .unwrap();
    assert!(st.success());
    assert_eq!(f.read(".w1mer/snapshots/01/src.txt"), "v1");
    f.ok(&["snapshot", "01"]);
    assert_eq!(f.read(".w1mer/snapshots/01/src.txt"), "v2");

    // An in-progress task has no end commit to snapshot.
    f.ok(&["batch", "start", "02"]);
    let err = f.fail(&["snapshot", "02"]);
    assert!(err.contains("in progress"), "{err}");

    // --prune removes the closed task's worktree; the open one stays.
    f.ok(&["snapshot", "01", "--prune"]);
    assert!(!f.path().join(".w1mer/snapshots/01").exists());
}

#[test]
fn cargo_wrapper_injects_isolated_target_dir() {
    let f = Fixture::new();
    // A fake cargo that prints the env var it was exec'd with.
    let bin = f.path().join("fakebin");
    std::fs::create_dir_all(&bin).unwrap();
    #[cfg(unix)]
    {
        std::fs::write(bin.join("cargo"), "#!/bin/sh\necho \"$CARGO_TARGET_DIR\"\n").unwrap();
        set_exec(&bin.join("cargo"));
    }
    #[cfg(not(unix))]
    {
        std::fs::write(bin.join("cargo.cmd"), "@echo %CARGO_TARGET_DIR%\r\n").unwrap();
    }
    let sep = if cfg!(windows) { ";" } else { ":" };
    let path = format!(
        "{}{sep}{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );

    let out = f
        .cmd()
        .env("PATH", &path)
        .args(["cargo", "--version"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("w1mer-reader-target"),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );

    // An explicitly set CARGO_TARGET_DIR wins over the injected default.
    let out = f
        .cmd()
        .env("PATH", &path)
        .env("CARGO_TARGET_DIR", "/custom")
        .args(["cargo", "nextest", "run"])
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&out.stdout).contains("/custom"));
}

#[test]
fn retitle_migrates_legacy_docs_end_to_end() {
    let f = Fixture::new();
    f.write(
        ".w1mer/detail/1336_test262_方向根因分析.md",
        "# test262 方向根因\n\n参见 detail/204_多_case_词法.md\n",
    );
    f.write(".w1mer/detail/204_多_case_词法.md", "# 多 case\n");
    f.ok(&[
        "set",
        "task",
        "12",
        "--register-if-missing",
        "--title",
        "test262 修复",
        "--doc",
        "detail/1336_test262_方向根因分析.md",
    ]);

    // check reports the violations and exits 1.
    let out = f.run(&["retitle", "--check"]);
    assert!(!out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    assert!(
        stdout.contains("detail/1336_test262_方向根因分析.md"),
        "{stdout}"
    );
    assert!(stdout.contains("frontmatter"), "{stdout}");
    assert!(stdout.contains("slug"), "{stdout}");

    // json mode parses and counts both slug names.
    let out = f.run(&["retitle", "--check", "--json"]);
    assert!(!out.status.success());
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["summary"]["docs_with_violations"], 2);
    assert_eq!(v["summary"]["slug"], 2);

    // apply migrates; check is then clean and the references follow.
    f.ok(&["retitle", "--apply"]);
    assert!(f.exists(".w1mer/detail/1336.md"));
    assert!(f.exists(".w1mer/detail/204.md"));
    assert!(!f.exists(".w1mer/detail/1336_test262_方向根因分析.md"));
    let out = f.run(&["retitle", "--check"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    let task_file = f.read(".w1mer/tasks/12/task.toml");
    assert!(task_file.contains("detail/1336.md"), "{task_file}");
    assert!(!task_file.contains("1336_test262"), "{task_file}");
    let card = f.read(".w1mer/detail/1336.md");
    assert!(card.contains("detail/204.md"), "{card}");
    let graph: serde_json::Value = serde_json::from_str(&f.read(".w1mer/doc_graph.json")).unwrap();
    let edges = graph["edges"].as_array().unwrap();
    assert!(edges.iter().any(|e| e["via"] == "body_ref"
        && e["from"] == "doc:detail/1336.md"
        && e["to"] == "doc:detail/204.md"));
}

#[test]
fn orphans_lists_json_and_archives() {
    let f = Fixture::new();
    f.ok(&["new", "task", "--title", "开放"]); // 01 todo
    f.ok(&["new", "detail", "--parent", "01", "--title", "甲"]); // detail/01.md -> open task
    f.ok(&["new", "task", "--title", "闭合"]); // 02
    f.ok(&["new", "detail", "--parent", "02", "--title", "乙"]); // detail/02.md -> task 02
    f.ok(&["set", "task", "02", "--state", "done"]);
    f.ok(&["new", "detail", "--title", "孤"]); // detail/03.md, no reference at all

    // The list: B (closed task) and C (no reference) are dead, A survives.
    let out = f.ok(&["orphans"]);
    assert!(out.contains("detail/02.md"), "{out}");
    assert!(out.contains("detail/03.md"), "{out}");
    assert!(!out.contains("detail/01.md"), "{out}");
    assert!(out.contains("orphans: 2 doc(s)"), "{out}");

    let v: serde_json::Value = serde_json::from_str(&f.ok(&["orphans", "--json"])).unwrap();
    assert_eq!(v["count"], 2);

    // doctor reports the count (a warning only; doctor still exits 0).
    let doc = f.ok(&["doctor"]);
    assert!(doc.contains("orphan doc(s)"), "{doc}");

    // --series restricts to one type; the review series has no orphans.
    let out = f.ok(&["orphans", "--series", "review"]);
    assert!(out.contains("orphans: none"), "{out}");

    // --archive packs, deletes, rebuilds the graph and commits the nested repo.
    f.ok(&["orphans", "--archive"]);
    assert!(!f.exists(".w1mer/detail/02.md"));
    assert!(!f.exists(".w1mer/detail/03.md"));
    assert!(f.exists(".w1mer/detail/01.md"));
    assert!(f.w1mer_log().contains("orphans: archived 2 doc(s)"));
    let graph: serde_json::Value = serde_json::from_str(&f.read(".w1mer/doc_graph.json")).unwrap();
    let doc_paths: Vec<&str> = graph["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|n| n["kind"] == "doc")
        .map(|n| n["path"].as_str().unwrap())
        .collect();
    assert_eq!(doc_paths, vec![".w1mer/detail/01.md"]);

    // The cold archive decodes back to exactly the two deleted docs.
    let gc = std::fs::read_dir(f.path().join(".w1mer/archive"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| p.extension().and_then(|e| e.to_str()) == Some("zst"))
        .expect("no gc archive");
    let file = std::fs::File::open(&gc).unwrap();
    let dec = zstd::stream::read::Decoder::new(file).unwrap();
    let mut ar = tar::Archive::new(dec);
    let mut names: Vec<String> = ar
        .entries()
        .unwrap()
        .map(|e| e.unwrap().path().unwrap().to_string_lossy().to_string())
        .collect();
    names.sort();
    assert_eq!(names, vec!["detail/02.md", "detail/03.md"]);
}

#[test]
fn staleness_reports_touched_and_touches() {
    let f = Fixture::new();
    f.write("crates/demo/src/lib.rs", "pub fn keep() {}\n");
    f.write("crates/demo/src/gone.rs", "pub fn vanishing() {}\n");
    f.git(&["add", "crates"]);
    f.git(&["commit", "-qm", "sources"]);

    // Four batches: four `batch-start:` boundaries in the nested repo.
    for task in ["01", "02", "03", "04"] {
        let title = format!("任务{task}");
        f.ok(&["new", "task", "--title", title.as_str()]);
        full_batch(&f, task, "main");
    }
    // 01: anchors fine, verified in the future -> untouched.
    f.write(
        ".w1mer/detail/01.md",
        "---\nid: '01'\ntask: '04'\nstate: active\ntitle: 未动\nanchors: crates/demo/src/lib.rs\nverified_at: '2099-01-01'\n---\n# 未动\n",
    );
    // 02: anchor file deleted; 03: symbol gone; 04: suspicious; 05: 未赋锚.
    // The two anchor-dead docs carry an old verified_at so doctor's batch
    // backstop sees them as unprocessed.
    f.write(
        ".w1mer/detail/02.md",
        "---\nid: '02'\ntask: ''\nstate: active\ntitle: 锚死\nanchors: crates/demo/src/gone.rs\nverified_at: '2020-01-01'\n---\n# 锚死\n",
    );
    f.write(
        ".w1mer/detail/03.md",
        "---\nid: '03'\ntask: ''\nstate: active\ntitle: 符号死\nanchors: crates/demo/src/lib.rs:vapor\nverified_at: '2020-01-01'\n---\n# 符号死\n",
    );
    f.write(
        ".w1mer/detail/04.md",
        "---\nid: '04'\ntask: '04'\nstate: active\ntitle: 可疑\nanchors: crates/demo/src/lib.rs\nverified_at: '2020-01-01'\n---\n# 可疑\n",
    );
    f.write(
        ".w1mer/detail/05.md",
        "---\nid: '05'\ntask: ''\nstate: active\ntitle: 未赋锚\nanchors: ''\nverified_at: ''\n---\n# 未赋锚\n",
    );
    std::fs::remove_file(f.path().join("crates/demo/src/gone.rs")).unwrap();
    f.git(&["add", "crates"]);
    f.git(&["commit", "-qm", "drop gone.rs"]);
    f.ok(&["build"]);

    let out = f.ok(&["staleness", "--report"]);
    assert!(
        out.contains("3 structural dead, 2 anchor dead, 1 suspicious, 1 unanchored"),
        "{out}"
    );
    assert!(out.contains("detail/02.md"), "{out}");
    assert!(out.contains("detail/03.md"), "{out}");
    assert!(out.contains("detail/04.md"), "{out}");
    assert!(!out.contains("detail/01.md"), "{out}");

    let v: serde_json::Value =
        serde_json::from_str(&f.ok(&["staleness", "--report", "--json"])).unwrap();
    assert_eq!(v["structural_dead"].as_array().unwrap().len(), 3);
    assert_eq!(v["anchor_dead"].as_array().unwrap().len(), 2);
    assert_eq!(v["suspicious"].as_array().unwrap().len(), 1);
    assert_eq!(v["unanchored"].as_array().unwrap().len(), 1);
    assert_eq!(v["threshold"], 3);

    // doctor's backstop: the two anchor-dead docs are older than 3 batches.
    let doc = f.ok(&["doctor"]);
    assert!(
        doc.contains("anchor-dead doc(s) older than 3 batches"),
        "{doc}"
    );

    // --touched: batch 04 is the most recently ended one; its range covers
    // the lib.rs change. Docs 01/03/04 anchor lib.rs and appear; doc 05 has
    // no anchors and stays out.
    f.write(
        "crates/demo/src/lib.rs",
        "pub fn keep() {}\npub fn added() {}\n",
    );
    f.git(&["add", "crates"]);
    f.git(&["commit", "-qm", "change lib"]);
    full_batch(&f, "05", "main"); // closes 04: end = the lib.rs change

    let out = f.ok(&["staleness", "--touched"]);
    assert!(out.contains("detail/01.md"), "{out}");
    assert!(out.contains("crates/demo/src/lib.rs"), "{out}");
    assert!(!out.contains("detail/05.md"), "{out}"); // 未赋锚 has no anchors

    // --touch stamps the HEAD short hash and commits the nested repo.
    f.ok(&["staleness", "--touch", "detail/01.md"]);
    let head = {
        let out = std::process::Command::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(f.path())
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout)
            .trim()
            .chars()
            .take(7)
            .collect::<String>()
    };
    let card = f.read(".w1mer/detail/01.md");
    assert!(card.contains(&format!("verified_at: {head}")), "{card}");
    assert!(f.w1mer_log().contains("staleness: touch detail/01.md"));
}

#[test]
fn roadmap_export_check_passes_when_synced_and_fails_without_writing_on_drift() {
    let f = Fixture::new();

    // The fresh scaffold's ROADMAP.md already matches the empty export view.
    let fresh = f.ok(&["roadmap", "export", "--check"]);
    assert!(fresh.contains("up to date"), "{fresh}");
    assert!(fresh.contains("0 task(s)"), "{fresh}");

    f.ok(&["new", "task", "--section", "perf", "--title", "任务"]);
    f.ok(&["set", "task", "01", "--effect", "效果摘要"]);
    f.ok(&["roadmap", "export", "--out", ".w1mer/ROADMAP.md"]);
    let synced = f.read(".w1mer/ROADMAP.md");
    assert!(
        synced.contains("| 01 | 任务 | — | todo |  | 效果摘要 |"),
        "{synced}"
    );
    let out = f.ok(&["roadmap", "export", "--check"]);
    assert!(out.contains("up to date"), "{out}");
    assert!(out.contains("1 task(s)"), "{out}");

    // Mutate task.toml directly, leaving ROADMAP.md stale.
    let task_path = ".w1mer/tasks/01/task.toml";
    let task_before = f
        .read(task_path)
        .replace("title = \"任务\"", "title = \"改过的标题\"");
    f.write(task_path, &task_before);
    let stale_bytes = f.read(".w1mer/ROADMAP.md");
    let nested_head = f.w1mer_git(&["rev-parse", "HEAD"]);
    let nested_status = f.w1mer_git(&["status", "--porcelain"]);

    let check = f.run(&["roadmap", "export", "--check"]);
    assert!(!check.status.success(), "--check must fail on drift");
    let stdout = String::from_utf8_lossy(&check.stdout);
    assert!(stdout.contains(".w1mer/ROADMAP.md"), "{stdout}");
    assert!(stdout.contains("stale"), "{stdout}");
    // The check is read-only: no file bytes, nested worktree, or commit move.
    assert_eq!(f.read(".w1mer/ROADMAP.md"), stale_bytes);
    assert_eq!(f.read(task_path), task_before);
    assert_eq!(f.w1mer_git(&["rev-parse", "HEAD"]), nested_head);
    assert_eq!(f.w1mer_git(&["status", "--porcelain"]), nested_status);

    // Regenerating the export makes --check pass again and picks up the title.
    f.ok(&["roadmap", "export", "--out", ".w1mer/ROADMAP.md"]);
    let regenerated = f.read(".w1mer/ROADMAP.md");
    assert!(regenerated.contains("改过的标题"), "{regenerated}");
    assert_ne!(regenerated, synced);
    let again = f.ok(&["roadmap", "export", "--check"]);
    assert!(again.contains("up to date"), "{again}");

    // --out selects the checked target instead of the default view.
    f.ok(&["roadmap", "export", "--out", "custom-roadmap.md"]);
    let custom = f.ok(&["roadmap", "export", "--check", "--out", "custom-roadmap.md"]);
    assert!(custom.contains("custom-roadmap.md"), "{custom}");
    assert!(custom.contains("up to date"), "{custom}");
}

#[test]
fn doctor_info_lines_do_not_warn_and_only_open_leaves_warn_for_missing_cards() {
    let f = Fixture::new();
    f.ok(&["new", "task", "--section", "perf", "--title", "Epic"]);
    f.ok(&["new", "task", "--parent", "01", "--title", "Leaf"]);
    f.schema_append("hooks:\n  batch_start: [\"true\"]\n");
    f.write(
        ".w1mer/artifact_registry.yaml",
        "version: 1\nrules:\n  - src: \"target/x\"\n    dest: /tmp/w1mer-doctor-test-artifacts\n",
    );

    let compact = f.ok(&["doctor"]);
    assert!(
        compact.contains("INFO  tasks: 2 tasks, 2 open, 0 closed"),
        "{compact}"
    );
    assert!(
        compact.contains("INFO  batch hooks (batch_start: true)"),
        "{compact}"
    );
    for line in compact.lines() {
        if line.starts_with("WARN") {
            assert!(!line.contains("tasks: 2 tasks"), "{line}");
            assert!(!line.contains("batch hooks ("), "{line}");
            assert!(!line.contains("artifact registry:"), "{line}");
        }
    }
    assert!(
        compact.contains("1 open leaf task(s) have no usable detail card"),
        "{compact}"
    );
    assert!(
        compact.contains("1 non-leaf open task(s) have no usable detail card"),
        "{compact}"
    );

    let verbose = f.ok(&["doctor", "--verbose"]);
    assert!(
        verbose.contains("INFO  artifact registry: 1 rule(s)"),
        "{verbose}"
    );
    assert!(
        verbose
            .lines()
            .any(|l| l.starts_with("WARN  ") && l.contains("01.1 has no detail card")),
        "{verbose}"
    );
    assert!(
        !verbose
            .lines()
            .any(|l| l.starts_with("WARN  ") && l.contains("01 has no detail card")),
        "{verbose}"
    );
    assert!(
        verbose
            .lines()
            .any(|l| l.starts_with("INFO  ") && l.contains("1 non-leaf open task(s)")),
        "{verbose}"
    );

    let json: serde_json::Value = serde_json::from_str(&f.ok(&["doctor", "--json"])).unwrap();
    assert!(json["info"].is_array(), "{json}");
    let warnings = json["warnings"].as_array().unwrap();
    assert!(
        !warnings
            .iter()
            .any(|w| w.as_str().unwrap().contains("tasks: 2 tasks")
                || w.as_str().unwrap().contains("batch hooks (")
                || w.as_str().unwrap().contains("artifact registry:")),
        "{json}"
    );
    let info = json["info"].as_array().unwrap();
    assert!(
        info.iter()
            .any(|w| w.as_str().unwrap().contains("tasks: 2 tasks")),
        "{json}"
    );
}

#[test]
fn doctor_missing_path_warning_includes_an_actionable_hint() {
    let f = Fixture::new();
    let out = f.cmd().env("PATH", "").args(["doctor"]).output().unwrap();
    assert!(out.status.success(), "{out:?}");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("w1mer is not on PATH; add ~/.local/bin to PATH"),
        "{stdout}"
    );
}

#[allow(dead_code)]
fn _assert_path_exists(p: PathBuf) {
    assert!(p.exists());
}

#[test]
fn role_done_registers_completion_with_implicit_join() {
    let f = Fixture::new();
    f.ok(&["new", "task", "--section", "perf", "--title", "任务"]);
    f.ok(&["batch", "start", "01"]);
    // No role-join first: forgetting the startup report must not block the
    // exit report; the join is recorded implicitly.
    let out = f.ok(&["role", "done", "01", "implementer"]);
    assert!(out.contains("role implementer done for 01"), "{out}");
    let state: serde_json::Value = serde_json::from_str(&f.read(".w1mer/STATE.json")).unwrap();
    let role = &state["tasks"]["01"]["roles"]["implementer"];
    assert_eq!(role["joined"], serde_json::json!(true));
    assert!(role["at"].is_string(), "{role}");
    assert_eq!(role["done"], serde_json::json!(true));
    assert!(role["done_at"].is_string(), "{role}");
    assert!(
        f.w1mer_log().contains("role-done: 01 implementer"),
        "{}",
        f.w1mer_log()
    );
    // The completeness criterion reads done: status shows the role DONE.
    let status = f.ok(&["status"]);
    assert!(status.contains("DONE"), "{status}");
}

#[test]
fn role_done_checklist_failure_blocks_done_and_reports_every_failure() {
    let f = Fixture::new();
    f.ok(&["new", "task", "--section", "perf", "--title", "任务"]);
    f.ok(&["batch", "start", "01"]);
    f.schema_append(
        r#"gates:
  role_done:
    implementer:
      - "echo first check >> checks.txt"
      - "exit 3"
      - "echo third check >> checks.txt"
      - "exit 7"
"#,
    );
    let err = f.fail(&["role", "done", "01", "implementer"]);
    // Both failures are reported at once...
    assert!(err.contains("exit 3"), "{err}");
    assert!(err.contains("exit 7"), "{err}");
    // ...and every checklist command ran despite the failures.
    let checks = f.read("checks.txt");
    assert!(checks.contains("first check"), "{checks}");
    assert!(checks.contains("third check"), "{checks}");
    // A failed checklist leaves the role not done.
    let state: serde_json::Value = serde_json::from_str(&f.read(".w1mer/STATE.json")).unwrap();
    assert_eq!(
        state["tasks"]["01"]["roles"]["implementer"]["done"],
        serde_json::json!(false)
    );
}

#[test]
fn late_role_done_is_a_protocol_violation() {
    let f = Fixture::new();
    f.ok(&["new", "task", "--section", "perf", "--title", "任务"]);
    f.ok(&["batch", "start", "01"]);
    f.ok(&["role", "join", "01", "implementer"]);
    f.write("work.txt", "done\n");
    f.git(&["add", "-A"]);
    f.git(&["commit", "-qm", "feat: work"]);
    f.ok(&["batch", "end", "01"]);
    let err = f.fail(&["role", "done", "01", "implementer"]);
    assert!(err.contains("late done is a protocol violation"), "{err}");
}

#[test]
fn role_start_gate_failure_blocks_the_join() {
    let f = Fixture::new();
    f.ok(&["new", "task", "--section", "perf", "--title", "任务"]);
    f.ok(&["batch", "start", "01"]);
    f.schema_append(
        r#"gates:
  role_start:
    implementer: ["exit 1"]
"#,
    );
    let err = f.fail(&["role", "join", "01", "implementer"]);
    assert!(err.contains("gate failed"), "{err}");
    let state: serde_json::Value = serde_json::from_str(&f.read(".w1mer/STATE.json")).unwrap();
    assert_eq!(
        state["tasks"]["01"]["roles"]["implementer"]["joined"],
        serde_json::json!(false)
    );
}

#[test]
fn role_done_noop_short_circuits_before_the_checklist() {
    let f = Fixture::new();
    f.ok(&["new", "task", "--section", "perf", "--title", "任务"]);
    f.ok(&["batch", "start", "01"]);
    f.schema_append(
        r#"gates:
  role_done:
    implementer: ["echo run >> checklist_runs.txt"]
"#,
    );
    f.ok(&["role", "done", "01", "implementer"]);
    assert_eq!(f.read("checklist_runs.txt").trim(), "run");
    let out = f.ok(&["role", "done", "01", "implementer"]);
    assert!(out.contains("already done for 01 (no-op)"), "{out}");
    // The second call short-circuited before the gate: it did not re-run.
    assert_eq!(f.read("checklist_runs.txt").trim(), "run");
}
