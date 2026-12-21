//! `w1mer roadmap export`: the Markdown view of `.w1mer/tasks/`.
//!
//! `ROADMAP.md` is an export view since 0.5.0, never the fact source: this
//! command regenerates its table from the task tree. Sections follow
//! `tasks/sections.txt` order; within a section, open tasks come first
//! (defer desc, id asc) and closed tasks sink (id asc). Every table keeps the
//! six-column shape `# | Task | Doc | Status | Defer | Effect`; the defer
//! cell is empty for a zero counter and the effect cell carries the task's
//! effect summary. `--out` writes the file; without it the view prints to
//! stdout. `--check` compares the generated view with the target file on disk
//! and never writes anything.

use anyhow::{Context, Result};
use std::path::{Path, PathBuf};

use crate::schema::Schema;
use crate::tasks::{self, Task};
use crate::util::{esc_cell, write_atomic, PLANNING_DIR};

pub struct ExportArgs {
    /// Write the view to this file instead of printing it.
    pub out: Option<PathBuf>,
    /// Compare the view with the file on disk and change nothing.
    pub check: bool,
}

pub fn run(cwd: &Path, schema: &Schema, args: &ExportArgs) -> Result<i32> {
    let open_states = schema
        .types
        .get("task")
        .map(|t| t.open_states.as_slice())
        .unwrap_or(&[]);
    let all = tasks::load_all(cwd)?;
    let ordered = tasks::ordered(all, true, &[], open_states, &tasks::section_order(cwd));
    let text = render_view(&ordered, open_states);
    if args.check {
        return check_view(cwd, &ordered, &text, args.out.as_deref());
    }
    match &args.out {
        Some(path) => {
            write_atomic(path, &text)?;
            println!("exported {} task(s) to {}", ordered.len(), path.display());
        }
        None => print!("{text}"),
    }
    Ok(0)
}

/// Read-only drift check for the export view. The target is `--out` when
/// given, else `.w1mer/ROADMAP.md`.
fn check_view(cwd: &Path, ordered: &[Task], expected: &str, out: Option<&Path>) -> Result<i32> {
    let (path, shown) = match out {
        Some(path) => (path.to_path_buf(), path.display().to_string()),
        None => (
            cwd.join(PLANNING_DIR).join("ROADMAP.md"),
            format!("{PLANNING_DIR}/ROADMAP.md"),
        ),
    };
    let current = match std::fs::read_to_string(&path) {
        Ok(text) => Some(text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => {
            return Err(e).with_context(|| format!("cannot read {}", path.display()));
        }
    };
    if current.as_deref() == Some(expected) {
        println!(
            "roadmap export check: {shown} is up to date ({} task(s))",
            ordered.len()
        );
        return Ok(0);
    }
    let detail = match &current {
        Some(text) => format!(
            "{} line(s) on disk vs {} generated from {} task(s)",
            text.lines().count(),
            expected.lines().count(),
            ordered.len()
        ),
        None => format!("missing ({} task(s) would be exported)", ordered.len()),
    };
    println!(
        "roadmap export check: {shown} is stale: {detail}; regenerate with \
         `w1mer roadmap export --out {shown}`"
    );
    Ok(1)
}

/// The view text: a header note, then one section block per section.
fn render_view(ordered: &[Task], open_states: &[String]) -> String {
    let mut out = String::new();
    out.push_str("# Roadmap（tasks/ 导出视图）\n\n");
    out.push_str("> 本文件由 `w1mer roadmap export` 从 `.w1mer/tasks/` 生成，是只读视图：\n");
    out.push_str("> 改任务请走 CLI（`set`/`new`/`defer`），不要手改本文件。\n");

    let mut current: Option<&str> = None;
    for t in ordered {
        if current != Some(t.section.as_str()) {
            if !out.ends_with('\n') {
                out.push('\n');
            }
            out.push_str(&format!("## {}\n\n", t.section));
            out.push_str(&format!("<!-- w1mer:task:{} -->\n\n", t.section));
            out.push_str("| # | Task | Doc | Status | Defer | Effect |\n");
            out.push_str("|---|------|-----|--------|-------|--------|\n");
            current = Some(&t.section);
        }
        out.push_str(&task_row(t, open_states));
        out.push('\n');
    }
    out
}

/// One view row in the fixed six-column shape: id, title, doc, state, defer,
/// effect. A zero defer stays an empty cell so the column count never shifts.
fn task_row(t: &Task, open_states: &[String]) -> String {
    let _ = open_states;
    let title = esc_cell(&t.title);
    let doc = esc_cell(&t.doc);
    let effect = esc_cell(&t.effect);
    let defer = if t.defer == 0 {
        String::new()
    } else {
        t.defer.to_string()
    };
    format!(
        "| {} | {} | {} | {} | {} | {} |",
        t.id, title, doc, t.state, defer, effect
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(id: &str, section: &str, state: &str, defer: i64, title: &str) -> Task {
        Task {
            id: id.into(),
            state: state.into(),
            section: section.into(),
            defer,
            doc: "detail/1.md".into(),
            title: title.into(),
            effect: String::new(),
            body: String::new(),
            goal: String::new(),
            acceptance: Vec::new(),
        }
    }

    #[test]
    fn view_groups_sections_with_six_columns_and_escaped_cells() {
        let open = vec!["todo".to_string(), "issue".to_string()];
        let mut a = t("01", "bug", "todo", 2, "甲任务");
        a.effect = "效果一".into();
        let mut b = t("02", "bug", "todo", 0, "乙任务|带竖线");
        b.effect = "效果|带竖线\\反斜杠".into();
        let c = t("03", "bug", "done", 0, "丙任务");
        let d = t("04", "perf", "todo", 0, "丁任务");
        let ordered = vec![a, b, c, d];
        let text = render_view(&ordered, &open);
        // Section order follows the input order; one six-column table per section.
        assert!(text.contains("## bug"), "{text}");
        assert!(text.contains("<!-- w1mer:task:bug -->"), "{text}");
        assert!(text.contains("## perf"), "{text}");
        assert!(
            text.contains("| # | Task | Doc | Status | Defer | Effect |"),
            "{text}"
        );
        assert!(
            text.contains("|---|------|-----|--------|-------|--------|"),
            "{text}"
        );
        // Non-zero defer fills the fifth cell; effect is always the sixth.
        assert!(
            text.contains("| 01 | 甲任务 | detail/1.md | todo | 2 | 效果一 |"),
            "{text}"
        );
        // Zero defer leaves an empty fifth cell, and title/doc/effect all escape
        // pipes and backslashes.
        assert!(
            text.contains(
                "| 02 | 乙任务\\|带竖线 | detail/1.md | todo |  | 效果\\|带竖线\\\\反斜杠 |"
            ),
            "{text}"
        );
        assert!(!text.contains("| 0 |"), "{text}");
        // Closed tasks keep their row and an empty effect still ends the row.
        assert!(
            text.contains("| 03 | 丙任务 | detail/1.md | done |  |  |"),
            "{text}"
        );
    }
}
