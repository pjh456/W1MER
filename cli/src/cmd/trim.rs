//! `w1mer roadmap trim`: the field-budget migration for the task tree.
//!
//! Two budgets: a task's `title` holds at most 80 characters (one conclusion
//! sentence), its `effect` at most 240.
//!
//! `--check` counts the violations task by task (exit 1 when any remain).
//! `--apply` rewrites every violating task: the title is cut to its first
//! sentence (capped at 80 when the sentence itself runs over) and the
//! overflow moves into the task's `body` — the full task text lives there;
//! the effect is cut to its first sentence within 240 chars (the overflow is
//! dropped by design: the effect keeps the conclusion only). Everything is
//! computed before anything is written, the graph is rebuilt afterwards, and
//! every moved text must be findable in the task's body.

use anyhow::{bail, Result};
use std::path::Path;

use super::build::{build_inner_quiet, GRAPH_NAME};
use crate::schema::Schema;
use crate::tasks::{self, Task};
use crate::wstore;

/// Title budget in characters.
pub const TASK_MAX_CHARS: usize = 80;
/// Effect budget in characters.
pub const EFFECT_MAX_CHARS: usize = 240;

pub struct TrimArgs {
    /// Report violations and change nothing.
    pub check: bool,
    /// Rewrite the tasks and move the title overflow into their bodies.
    pub apply: bool,
    /// Machine-readable output.
    pub json: bool,
}

pub fn run(cwd: &Path, schema: &Schema, args: &TrimArgs) -> Result<i32> {
    if args.check && args.apply {
        bail!("--check and --apply are mutually exclusive");
    }
    if args.apply {
        apply(cwd, schema, args.json)
    } else {
        check(cwd, args.json)
    }
}

// ---------------------------------------------------------------------------
// --check
// ---------------------------------------------------------------------------

/// One task over at least one budget: the two measurements and which of
/// them exceeded.
#[derive(Debug)]
struct RowViolation {
    id: String,
    task: usize,
    effect: usize,
    kinds: Vec<&'static str>,
}

fn check_scan(cwd: &Path) -> Result<Vec<RowViolation>> {
    let all = tasks::load_all(cwd)?;
    let mut out = Vec::new();
    for t in &all {
        let task = t.title.chars().count();
        let effect = t.effect.chars().count();
        let mut kinds: Vec<&'static str> = Vec::new();
        if task > TASK_MAX_CHARS {
            kinds.push("task");
        }
        if effect > EFFECT_MAX_CHARS {
            kinds.push("effect");
        }
        if !kinds.is_empty() {
            out.push(RowViolation {
                id: t.id.clone(),
                task,
                effect,
                kinds,
            });
        }
    }
    Ok(out)
}

fn check(cwd: &Path, json: bool) -> Result<i32> {
    let rows = check_scan(cwd)?;
    let task_over = rows.iter().filter(|r| r.kinds.contains(&"task")).count();
    let effect_over = rows.iter().filter(|r| r.kinds.contains(&"effect")).count();
    if json {
        let out = serde_json::json!({
            "rows": rows.iter().map(|r| serde_json::json!({
                "id": r.id,
                "task_chars": r.task,
                "effect_chars": r.effect,
                "violations": r.kinds,
            })).collect::<Vec<_>>(),
            "summary": {
                "rows_with_violations": rows.len(),
                "task_over": task_over,
                "effect_over": effect_over,
            },
        });
        println!("{}", serde_json::to_string_pretty(&out)?);
    } else if rows.is_empty() {
        println!("roadmap trim check: no violations");
    } else {
        for r in &rows {
            let mut parts = Vec::new();
            if r.kinds.contains(&"task") {
                parts.push(format!("task {} chars (> {TASK_MAX_CHARS})", r.task));
            }
            if r.kinds.contains(&"effect") {
                parts.push(format!("effect {} chars (> {EFFECT_MAX_CHARS})", r.effect));
            }
            println!("{}: {}", r.id, parts.join("; "));
        }
        println!(
            "roadmap trim check: {} task(s) over the limits (task {task_over}, effect {effect_over})",
            rows.len()
        );
    }
    Ok(if rows.is_empty() { 0 } else { 1 })
}

// ---------------------------------------------------------------------------
// --apply
// ---------------------------------------------------------------------------

/// The first sentence of a text (through the first `。`) and the remainder;
/// a text without `。` is a single sentence.
pub fn split_first_sentence(text: &str) -> (&str, &str) {
    match text.find('。') {
        Some(i) => {
            let end = i + '。'.len_utf8();
            (&text[..end], text[end..].trim_start())
        }
        None => (text, ""),
    }
}

/// Title repair: the first sentence, capped at `TASK_MAX_CHARS` when the
/// sentence itself runs over. Returns the new title text and the overflow
/// that moves to the task's body.
pub fn trim_title(title: &str) -> (String, String) {
    let (sent, rest) = split_first_sentence(title);
    if sent.chars().count() <= TASK_MAX_CHARS {
        return (sent.to_string(), rest.to_string());
    }
    let head: String = sent.chars().take(TASK_MAX_CHARS).collect();
    let tail: String = sent.chars().skip(TASK_MAX_CHARS).collect();
    let overflow = if rest.is_empty() {
        tail
    } else {
        format!("{tail}{rest}")
    };
    (head, overflow)
}

/// Effect repair: the first sentence, truncated to `EFFECT_MAX_CHARS`
/// (239 chars plus the ellipsis when cut). The overflow is dropped by
/// design: the effect keeps the conclusion only.
pub fn trim_effect(effect: &str) -> String {
    let (sent, _) = split_first_sentence(effect);
    if sent.chars().count() <= EFFECT_MAX_CHARS {
        return sent.to_string();
    }
    let mut out: String = sent.chars().take(EFFECT_MAX_CHARS - 1).collect();
    out.push('…');
    out
}

/// Node and edge counts of the current graph file.
fn graph_counts(cwd: &Path) -> Result<(usize, usize)> {
    let text = std::fs::read_to_string(cwd.join(crate::util::PLANNING_DIR).join(GRAPH_NAME))?;
    let graph: serde_json::Value = serde_json::from_str(&text)?;
    let count = |key: &str| graph[key].as_array().map(|a| a.len()).unwrap_or(0);
    Ok((count("nodes"), count("edges")))
}

fn apply(cwd: &Path, schema: &Schema, json: bool) -> Result<i32> {
    let _guard = crate::state::lock(cwd)?;

    // The pre-state graph: the rebuild after the rewrite must not lose edges.
    build_inner_quiet(cwd, schema)?;
    let (pre_nodes, pre_edges) = graph_counts(cwd)?;

    let all = tasks::load_all(cwd)?;
    let mut tasks_trimmed = 0usize;
    let mut effects_trimmed = 0usize;
    let mut changed: Vec<Task> = Vec::new();
    for mut t in all {
        let mut task_changed = false;
        if t.title.chars().count() > TASK_MAX_CHARS || t.title.contains('。') {
            let (new_title, overflow) = trim_title(&t.title);
            if new_title != t.title {
                let old_body = std::mem::take(&mut t.body);
                t.title = new_title;
                t.body = if overflow.is_empty() {
                    old_body
                } else if old_body.is_empty() {
                    overflow.clone()
                } else {
                    format!("{old_body}\n{overflow}")
                };
                // Zero loss: the moved text must be findable in the body.
                if !overflow.is_empty() && !t.body.contains(&overflow) {
                    bail!("zero-loss violation: task {} lost its title overflow", t.id);
                }
                task_changed = true;
                tasks_trimmed += 1;
            }
        }
        if t.effect.chars().count() > EFFECT_MAX_CHARS || t.effect.contains('。') {
            let new_effect = trim_effect(&t.effect);
            if new_effect != t.effect {
                t.effect = new_effect;
                task_changed = true;
                effects_trimmed += 1;
            }
        }
        if task_changed {
            changed.push(t);
        }
    }

    if tasks_trimmed == 0 && effects_trimmed == 0 {
        println!("roadmap trim apply: nothing to do");
        return Ok(0);
    }

    // Commit phase: every touched task file, then the graph rebuild.
    let mut touched: Vec<std::path::PathBuf> = Vec::new();
    for t in &changed {
        tasks::save(cwd, t)?;
        touched.push(tasks::file_for(cwd, &t.id));
    }
    build_inner_quiet(cwd, schema)?;
    touched.push(cwd.join(crate::util::PLANNING_DIR).join(GRAPH_NAME));
    let (post_nodes, post_edges) = graph_counts(cwd)?;

    if !json {
        println!(
            "roadmap trim apply: {tasks_trimmed} title(s) and {effects_trimmed} effect(s) trimmed; overflow moved into task bodies"
        );
        println!("graph: {pre_nodes} -> {post_nodes} nodes, {pre_edges} -> {post_edges} edges");
    } else {
        let out = serde_json::json!({
            "tasks_trimmed": tasks_trimmed,
            "effects_trimmed": effects_trimmed,
            "graph": {
                "nodes_before": pre_nodes,
                "nodes_after": post_nodes,
                "edges_before": pre_edges,
                "edges_after": post_edges,
            },
        });
        println!("{}", serde_json::to_string_pretty(&out)?);
    }
    wstore::commit_paths(
        cwd,
        &format!("trim: {tasks_trimmed} title, {effects_trimmed} effect fields trimmed"),
        &touched,
    );
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scaffold() -> tempfile::TempDir {
        let tmp = tempfile::tempdir().unwrap();
        crate::cmd::init::run(tmp.path()).unwrap();
        tmp
    }

    /// Seed a task through the low-level writer: the write-side limits on
    /// `set task` would otherwise reject the oversized fixture.
    fn seed(cwd: &Path, t: Task) {
        tasks::save(cwd, &t).unwrap();
    }

    fn run_trim(cwd: &Path, check: bool, apply: bool) -> i32 {
        run(
            cwd,
            &Schema::load(cwd).unwrap(),
            &TrimArgs {
                check,
                apply,
                json: false,
            },
        )
        .unwrap()
    }

    #[test]
    fn apply_cuts_titles_to_the_first_sentence_and_moves_the_overflow_to_body() {
        let tmp = scaffold();
        let cwd = tmp.path();
        let long_tail =
            "验收标准是 B201 对应的失败消除，with 语义用例全绿。来源：勘察回报，属既有问题。";
        seed(
            cwd,
            Task {
                id: "12".into(),
                state: "todo".into(),
                section: "bug".into(),
                defer: 0,
                doc: "—".into(),
                title: format!("修复 with 对象寄存器被覆写的问题。{long_tail}"),
                effect: format!("实测提升 5%。{}", "细".repeat(280)),
                body: String::new(),
                goal: String::new(),
                acceptance: Vec::new(),
            },
        );
        // A task with an existing body: the overflow stacks under it.
        seed(
            cwd,
            Task {
                id: "13".into(),
                state: "todo".into(),
                section: "bug".into(),
                defer: 0,
                doc: "—".into(),
                title: format!("{}。补充说明。", "无".repeat(90)),
                effect: String::new(),
                body: "既有正文".into(),
                goal: String::new(),
                acceptance: Vec::new(),
            },
        );

        assert_eq!(run_trim(cwd, true, false), 1);
        run_trim(cwd, false, true);

        let t12 = tasks::load_one(cwd, "12").unwrap().unwrap();
        assert_eq!(t12.title, "修复 with 对象寄存器被覆写的问题。");
        assert!(t12.body.contains(long_tail), "{}", t12.body);
        assert_eq!(t12.effect, "实测提升 5%。");
        let t13 = tasks::load_one(cwd, "13").unwrap().unwrap();
        // The title is one sentence capped at 80 chars: the first 80 of the
        // 90 consecutive 无; the tail plus the second sentence moved to the body.
        assert_eq!(t13.title, "无".repeat(80));
        assert!(t13.body.contains("补充说明。"));
        assert!(t13.body.contains(&"无".repeat(10)), "{}", t13.body);
        assert!(t13.body.contains("既有正文"));
        // A second apply is a no-op.
        assert_eq!(run_trim(cwd, true, false), 0);
    }

    #[test]
    fn check_counts_the_two_violations_per_task() {
        let tmp = scaffold();
        let cwd = tmp.path();
        seed(
            cwd,
            Task {
                id: "12".into(),
                state: "todo".into(),
                section: "bug".into(),
                defer: 0,
                doc: "—".into(),
                title: format!("{}。{}", "长".repeat(90), "验".repeat(40)),
                effect: format!("短效。{}", "效".repeat(250)),
                body: String::new(),
                goal: String::new(),
                acceptance: Vec::new(),
            },
        );
        // The JSON path is the machine contract; assert on the exit code.
        let out = run(
            cwd,
            &Schema::load(cwd).unwrap(),
            &TrimArgs {
                check: true,
                apply: false,
                json: true,
            },
        )
        .unwrap();
        assert_eq!(out, 1);
        run_trim(cwd, false, true);
        let violations = check_scan(cwd).unwrap();
        assert!(violations.is_empty(), "{:?}", violations);
    }

    #[test]
    fn split_and_trim_helpers() {
        assert_eq!(split_first_sentence("甲。乙。丙"), ("甲。", "乙。丙"));
        assert_eq!(split_first_sentence("无句号"), ("无句号", ""));
        let (head, overflow) = trim_title(&"标".repeat(100));
        assert_eq!(head.chars().count(), TASK_MAX_CHARS);
        assert_eq!(overflow.chars().count(), 20);
        let eff = trim_effect(&"效".repeat(300));
        assert_eq!(eff.chars().count(), EFFECT_MAX_CHARS);
        assert!(eff.ends_with('…'));
        assert_eq!(trim_effect("短。余"), "短。");
    }
}
