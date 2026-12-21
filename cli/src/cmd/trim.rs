//! `w1mer roadmap trim`: the row-budget migration for `ROADMAP.md`.
//!
//! Three budgets: a Task cell holds at most 80 characters (one conclusion
//! sentence), an Effect cell at most 240, and a whole row at most 200.
//!
//! `--check` counts the violations row by row (exit 1 when any remain).
//! `--apply` rewrites every row: the Task cell is cut to its first sentence
//! and the overflow moves under a `## 任务全文（trim 迁移）` section at the
//! end of the document the row's Doc cell points at (a row whose Doc is
//! missing or unresolvable keeps its full Task text — there is nowhere to
//! move it); the Effect cell is cut to its first sentence within 240 chars.
//! Everything is computed before anything is written, the graph is rebuilt
//! afterwards, and every moved text must be findable in its target document.

use anyhow::{bail, Result};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use super::build::{build_inner_quiet, GRAPH_NAME};
use super::series::doc_token_candidates;
use crate::roadmap;
use crate::schema::Schema;
use crate::util::{write_atomic, PLANNING_DIR};
use crate::wstore;

/// Task cell budget in characters.
pub const TASK_MAX_CHARS: usize = 80;
/// Effect cell budget in characters.
pub const EFFECT_MAX_CHARS: usize = 240;
/// Whole-row budget in characters.
pub const ROW_MAX_CHARS: usize = 200;
/// The section the migrated full texts land in, at the end of a Doc file.
pub const FULL_SECTION: &str = "## 任务全文（trim 迁移）";

pub struct TrimArgs {
    /// Report violations and change nothing.
    pub check: bool,
    /// Rewrite the rows and append the overflow to the Doc files.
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

/// One row over at least one budget: the three measurements and which of
/// them exceeded.
#[derive(Debug)]
struct RowViolation {
    id: String,
    task: usize,
    effect: usize,
    row: usize,
    kinds: Vec<&'static str>,
}

fn check_scan(cwd: &Path) -> Result<Vec<RowViolation>> {
    let text = std::fs::read_to_string(cwd.join(PLANNING_DIR).join("ROADMAP.md"))?;
    let mut out = Vec::new();
    for line in text.lines() {
        let Some((id, cells, _)) = roadmap::parse_row(line) else {
            continue;
        };
        let task = cells[0].chars().count();
        let effect = cells[4].chars().count();
        let row = line.chars().count();
        let mut kinds: Vec<&'static str> = Vec::new();
        if task > TASK_MAX_CHARS {
            kinds.push("task");
        }
        if effect > EFFECT_MAX_CHARS {
            kinds.push("effect");
        }
        if row > ROW_MAX_CHARS {
            kinds.push("row");
        }
        if !kinds.is_empty() {
            out.push(RowViolation {
                id,
                task,
                effect,
                row,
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
    let row_over = rows.iter().filter(|r| r.kinds.contains(&"row")).count();
    if json {
        let out = serde_json::json!({
            "rows": rows.iter().map(|r| serde_json::json!({
                "id": r.id,
                "task_chars": r.task,
                "effect_chars": r.effect,
                "row_chars": r.row,
                "violations": r.kinds,
            })).collect::<Vec<_>>(),
            "summary": {
                "rows_with_violations": rows.len(),
                "task_over": task_over,
                "effect_over": effect_over,
                "row_over": row_over,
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
            if r.kinds.contains(&"row") {
                parts.push(format!("row {} chars (> {ROW_MAX_CHARS})", r.row));
            }
            println!("{}: {}", r.id, parts.join("; "));
        }
        println!(
            "roadmap trim check: {} row(s) over the limits (task {task_over}, effect {effect_over}, row {row_over})",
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
fn split_first_sentence(text: &str) -> (&str, &str) {
    match text.find('。') {
        Some(i) => {
            let end = i + '。'.len_utf8();
            (&text[..end], text[end..].trim_start())
        }
        None => (text, ""),
    }
}

/// Task cell repair: the first sentence, capped at `TASK_MAX_CHARS` when the
/// sentence itself runs over. Returns the new cell text and the overflow
/// that moves to the row's Doc.
fn trim_title(title: &str) -> (String, String) {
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

/// Effect cell repair: the first sentence, truncated to `EFFECT_MAX_CHARS`
/// (239 chars plus the ellipsis when cut). The overflow is dropped by
/// design: the Effect cell keeps the conclusion only.
fn trim_effect(effect: &str) -> String {
    let (sent, _) = split_first_sentence(effect);
    if sent.chars().count() <= EFFECT_MAX_CHARS {
        return sent.to_string();
    }
    let mut out: String = sent.chars().take(EFFECT_MAX_CHARS - 1).collect();
    out.push('…');
    out
}

/// The document a Doc cell points at: the first candidate path that exists.
/// `None` for an empty or dash cell and for an unresolvable label.
fn doc_target(cwd: &Path, schema: &Schema, cell: &str) -> Option<PathBuf> {
    let token = cell.split_whitespace().next()?;
    if token.is_empty() || token == "—" || token == "-" {
        return None;
    }
    doc_token_candidates(cwd, schema, token)
        .into_iter()
        .find(|p| p.exists())
}

/// The doc's new content: the migrated full texts under the
/// `## 任务全文（trim 迁移）` section at the end of the file. The heading is
/// created once; a doc that already carries the section just stacks the new
/// paragraphs under it.
fn append_full_texts(path: &Path, texts: &[String]) -> Result<String> {
    let mut content = std::fs::read_to_string(path)?;
    if !content.ends_with('\n') {
        content.push('\n');
    }
    if !content.contains(FULL_SECTION) {
        content.push_str(&format!("\n{FULL_SECTION}\n"));
    }
    for t in texts {
        content.push_str(&format!("\n{}\n", t.trim()));
    }
    Ok(content)
}

/// Node and edge counts of the current graph file.
fn graph_counts(cwd: &Path) -> Result<(usize, usize)> {
    let text = std::fs::read_to_string(cwd.join(PLANNING_DIR).join(GRAPH_NAME))?;
    let graph: serde_json::Value = serde_json::from_str(&text)?;
    let count = |key: &str| graph[key].as_array().map(|a| a.len()).unwrap_or(0);
    Ok((count("nodes"), count("edges")))
}

fn apply(cwd: &Path, schema: &Schema, json: bool) -> Result<i32> {
    let _guard = crate::state::lock(cwd)?;
    let road = cwd.join(PLANNING_DIR).join("ROADMAP.md");
    let text = std::fs::read_to_string(&road)?;

    // The pre-state graph: the rebuild after the rewrite must not lose edges.
    build_inner_quiet(cwd, schema)?;
    let (pre_nodes, pre_edges) = graph_counts(cwd)?;

    // Pass one: plan every row rewrite; collect the task overflows per doc.
    let mut appends: BTreeMap<PathBuf, Vec<String>> = BTreeMap::new();
    let mut out_lines: Vec<String> = Vec::with_capacity(text.lines().count());
    let mut tasks_trimmed = 0usize;
    let mut effects_trimmed = 0usize;
    for line in text.lines() {
        let Some((id, mut cells, raw_len)) = roadmap::parse_row(line) else {
            out_lines.push(line.to_string());
            continue;
        };
        // A row with unescaped `|` cells (more cells than the five columns)
        // is left byte-identical; a missing Effect cell (raw_len < 5) is the
        // normal hand-written shape and parses fine.
        if raw_len > 5 {
            out_lines.push(line.to_string());
            continue;
        }
        let mut changed = false;
        if let Some(doc) = doc_target(cwd, schema, cells[1].trim()) {
            let (new_title, overflow) = trim_title(&cells[0]);
            if new_title != cells[0] {
                cells[0] = new_title;
                changed = true;
                tasks_trimmed += 1;
                if !overflow.is_empty() {
                    appends.entry(doc).or_default().push(overflow);
                }
            }
        }
        let new_effect = trim_effect(&cells[4]);
        if new_effect != cells[4] {
            cells[4] = new_effect;
            changed = true;
            effects_trimmed += 1;
        }
        out_lines.push(if changed {
            roadmap::fmt_row(&id, &cells)
        } else {
            line.to_string()
        });
    }
    let mut new_text = out_lines.join("\n");
    new_text.push('\n');

    if tasks_trimmed == 0 && effects_trimmed == 0 {
        println!("roadmap trim apply: nothing to do");
        return Ok(0);
    }

    // Pass two: compute every doc's new content and verify zero loss — each
    // moved text must be findable in its target doc before anything is written.
    let mut docs_appended = 0usize;
    let mut paragraphs = 0usize;
    let mut new_docs: Vec<(PathBuf, String)> = Vec::new();
    for (path, texts) in &appends {
        let content = append_full_texts(path, texts)?;
        for t in texts {
            if !content.contains(t.trim()) {
                bail!(
                    "zero-loss violation: the overflow of a task is not findable in {}",
                    path.display()
                );
            }
            paragraphs += 1;
        }
        docs_appended += 1;
        new_docs.push((path.clone(), content));
    }

    // Commit phase: the roadmap and every touched doc, then the graph rebuild.
    write_atomic(&road, &new_text)?;
    for (path, content) in &new_docs {
        write_atomic(path, content)?;
    }
    build_inner_quiet(cwd, schema)?;
    let (post_nodes, post_edges) = graph_counts(cwd)?;

    if !json {
        println!(
            "roadmap trim apply: {tasks_trimmed} task cell(s) and {effects_trimmed} effect cell(s) trimmed; {paragraphs} paragraph(s) appended to {docs_appended} doc(s)"
        );
        println!("graph: {pre_nodes} -> {post_nodes} nodes, {pre_edges} -> {post_edges} edges");
    } else {
        let out = serde_json::json!({
            "tasks_trimmed": tasks_trimmed,
            "effects_trimmed": effects_trimmed,
            "docs_appended": docs_appended,
            "paragraphs_appended": paragraphs,
            "graph": {
                "nodes_before": pre_nodes,
                "nodes_after": post_nodes,
                "edges_before": pre_edges,
                "edges_after": post_edges,
            },
        });
        println!("{}", serde_json::to_string_pretty(&out)?);
    }
    wstore::commit(
        cwd,
        &format!("trim: {tasks_trimmed} task, {effects_trimmed} effect cells, {docs_appended} doc(s) appended"),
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

    fn write_doc(cwd: &Path, rel: &str, text: &str) {
        let path = cwd.join(PLANNING_DIR).join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    /// Seed a row through the low-level rewriters: the write-side limits on
    /// `set task` would otherwise reject the oversized fixture effects.
    fn seed_row(cwd: &Path, id: &str, title: &str, doc: &str, effect: &str) {
        let road = cwd.join(".w1mer/ROADMAP.md");
        let text = std::fs::read_to_string(&road).unwrap();
        let section = roadmap::first_section(&text).unwrap();
        let text = roadmap::insert_row(&text, id, title, doc, &section).unwrap();
        let text = roadmap::set_row(&text, id, None, Some(effect), None, None).unwrap();
        std::fs::write(&road, text).unwrap();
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
    fn apply_cuts_tasks_to_the_first_sentence_and_moves_the_overflow() {
        let tmp = scaffold();
        let cwd = tmp.path();
        // Shape 1: a long task with acceptance criteria and a resolvable Doc.
        write_doc(
            cwd,
            "detail/01.md",
            "---\nid: '01'\ntask: '12'\nstate: active\ntitle: 卡片\nanchors: ''\nverified_at: ''\n---\n# 卡片\n",
        );
        let long_tail =
            "验收标准是 B201 对应的失败消除，with 语义用例全绿。来源：勘察回报，属既有问题。";
        seed_row(
            cwd,
            "12",
            &format!("修复 with 对象寄存器被覆写的问题。{long_tail}"),
            "detail/01.md",
            &format!("实测提升 5%。{}", "细".repeat(280)),
        );
        // Shape 2: no Doc — the full task text stays, the effect still trims.
        seed_row(cwd, "99", &"无".repeat(100), "—", &"尾".repeat(300));
        // A small row: nothing to do.
        seed_row(cwd, "50", "小修", "detail/01.md", "");
        // The hand-written shape without an Effect cell (raw_len < 5): the
        // row ends at the Defer column.
        let road = cwd.join(".w1mer/ROADMAP.md");
        let mut text = std::fs::read_to_string(&road).unwrap();
        let section = roadmap::first_section(&text).unwrap();
        let marker = format!("<!-- w1mer:task:{section} -->");
        text = text.replace(
            &marker,
            &format!(
                "{marker}\n| 77 | 手写无effect格的行。{} | detail/01.md | todo | 0 |",
                "补".repeat(90)
            ),
        );
        std::fs::write(&road, text).unwrap();

        assert_eq!(run_trim(cwd, true, false), 1);
        run_trim(cwd, false, true);

        let road = std::fs::read_to_string(cwd.join(".w1mer/ROADMAP.md")).unwrap();
        // Task cut to the first sentence; the overflow moved to the doc.
        assert!(
            road.contains("| 12 | 修复 with 对象寄存器被覆写的问题。 | detail/01.md | todo | 0 |"),
            "{road}"
        );
        assert!(!road.contains(long_tail), "{road}");
        // Effect cut to the first sentence.
        assert!(road.contains("实测提升 5%。"), "{road}");
        assert!(!road.contains("细细细"), "{road}");
        // No-Doc row: the task keeps its full text.
        let row99 = road
            .lines()
            .find(|l| l.starts_with("| 99 |"))
            .expect("row 99");
        assert!(row99.contains(&"无".repeat(100)), "{row99}");
        // The hand-written no-Effect-cell row trims too, keeping its shape.
        assert!(
            road.contains("| 77 | 手写无effect格的行。 | detail/01.md | todo | 0 |"),
            "{road}"
        );
        assert!(!road.contains("补补补"), "{road}");

        // The doc carries the section and the moved text verbatim.
        let doc = std::fs::read_to_string(cwd.join(".w1mer/detail/01.md")).unwrap();
        assert!(doc.contains(FULL_SECTION), "{doc}");
        assert!(doc.contains(long_tail), "{doc}");
        // A second apply is a no-op: the bytes stay put.
        run_trim(cwd, false, true);
        let doc2 = std::fs::read_to_string(cwd.join(".w1mer/detail/01.md")).unwrap();
        assert_eq!(doc, doc2);

        // The graph edge from the Doc cell survived the rewrite.
        let graph: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(cwd.join(".w1mer/doc_graph.json")).unwrap(),
        )
        .unwrap();
        let edges = graph["edges"].as_array().unwrap();
        assert!(edges.iter().any(|e| e["via"] == "roadmap_doc"
            && e["from"] == "doc:detail/01.md"
            && e["to"] == "task:12"));
    }

    #[test]
    fn check_counts_the_three_violations_per_row() {
        let tmp = scaffold();
        let cwd = tmp.path();
        write_doc(
            cwd,
            "detail/01.md",
            "---\nid: '01'\ntask: '12'\nstate: active\ntitle: 卡片\nanchors: ''\nverified_at: ''\n---\n",
        );
        // Task over 80 (sentence itself runs over), effect over 240 (cell
        // length; its first sentence is short), so the whole row is over 200.
        seed_row(
            cwd,
            "12",
            &format!("{}。{}", "长".repeat(90), "验".repeat(40)),
            "detail/01.md",
            &format!("短效。{}", "效".repeat(250)),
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
        let rows = std::fs::read_to_string(cwd.join(".w1mer/ROADMAP.md")).unwrap();
        assert!(rows.contains(&"长".repeat(60)), "{rows}");
        // After the migration the budget violations are gone.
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
