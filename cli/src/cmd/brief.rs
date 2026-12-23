//! `brief`: a self-contained status card for sub-agent startup.
//!
//! Replaces reading the task tree + HANDOFF.md + STATE.json together: the
//! current batch state, open-task counts per section, the oldest open tasks,
//! and the CI push counter when the project keeps one. The whole card is
//! hard-capped at 200 lines so it fits any sub-agent context budget.

use anyhow::Result;
use std::path::Path;

use crate::schema::Schema;
use crate::state;
use crate::util::{truncate_chars, PLANNING_DIR};

/// Hard budget of the card, in lines.
const MAX_LINES: usize = 200;
/// How many of the oldest open tasks the card lists.
const OLDEST: usize = 10;
/// Title budget of the short task line (same as `list`).
const TITLE_CHARS: usize = 60;

pub fn run_brief(cwd: &Path, schema: &Schema) -> Result<()> {
    let mut lines: Vec<String> = Vec::new();
    batch_section(cwd, &mut lines)?;
    open_section(cwd, schema, &mut lines);
    push_section(cwd, &mut lines);
    for line in lines.into_iter().take(MAX_LINES) {
        println!("{line}");
    }
    Ok(())
}

/// Current batch state from STATE.json; a compact version of `status`.
fn batch_section(cwd: &Path, lines: &mut Vec<String>) -> Result<()> {
    lines.push("## batch".into());
    let st = state::load(cwd)?;
    let Some(cur) = st.current.clone() else {
        lines.push("current: none (no active batch)".into());
        return Ok(());
    };
    let Some(entry) = st.tasks.get(&cur) else {
        lines.push(format!("current: {cur} (no record in STATE.json)"));
        return Ok(());
    };
    lines.push(format!(
        "current: {cur}  type={}  base={}  end={}",
        entry.kind.as_str(),
        entry.base.as_deref().unwrap_or("-"),
        entry.end.as_deref().unwrap_or("-"),
    ));
    // Compact three-state view: done / working / MISSING (the existing case
    // style: active states lowercase, the never-joined state shouting).
    let roles: Vec<String> = entry
        .kind
        .expected_roles()
        .iter()
        .map(|r| {
            let state = if entry.done(r) {
                "done"
            } else if entry.joined(r) {
                "working"
            } else {
                "MISSING"
            };
            format!("{r}={state}")
        })
        .collect();
    lines.push(format!("roles: {}", roles.join(" ")));
    let missing = entry.not_done_roles();
    let status = if entry.end.is_none() {
        "IN PROGRESS"
    } else if missing.is_empty() {
        "COMPLETE"
    } else {
        "INCOMPLETE"
    };
    lines.push(format!("status: {status}"));
    Ok(())
}

/// Open-task counts per section plus the oldest open tasks (id order).
fn open_section(cwd: &Path, schema: &Schema, lines: &mut Vec<String>) {
    lines.push("## open tasks by section".into());
    let open_states = schema
        .types
        .get("task")
        .map(|t| t.open_states.as_slice())
        .unwrap_or(&[]);
    let Ok(all) = crate::tasks::load_all(cwd) else {
        lines.push("(no tasks/)".into());
        return;
    };
    let rows = crate::tasks::ordered(
        all,
        false,
        &schema.frozen_sections,
        open_states,
        &crate::tasks::section_order(cwd),
    );
    let open: Vec<&crate::tasks::Task> =
        rows.iter().filter(|t| t.is_open_in(open_states)).collect();

    let mut sections: Vec<(String, usize)> = Vec::new();
    for t in &open {
        match sections.iter_mut().find(|(s, _)| *s == t.section) {
            Some((_, n)) => *n += 1,
            None => sections.push((t.section.clone(), 1)),
        }
    }
    for (name, n) in &sections {
        lines.push(format!("{name}: {n}"));
    }
    lines.push(format!("total: {}", open.len()));

    lines.push("## oldest open tasks".into());
    let mut by_id: Vec<&&crate::tasks::Task> = open.iter().collect();
    by_id.sort_by_key(|t| crate::roadmap::id_key(&t.id));
    for t in by_id.into_iter().take(OLDEST) {
        lines.push(format!(
            "  {:<8} {:<10} {}",
            t.id,
            t.state,
            truncate_chars(&t.title, TITLE_CHARS)
        ));
    }
}

/// The CI push counter, when the project keeps `.w1mer/ci_push_state.json`.
fn push_section(cwd: &Path, lines: &mut Vec<String>) {
    let path = cwd.join(PLANNING_DIR).join("ci_push_state.json");
    let Ok(text) = std::fs::read_to_string(&path) else {
        return;
    };
    lines.push("## ci push".into());
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) else {
        lines.push("ci_push_state.json unreadable".into());
        return;
    };
    if let Some(n) = v.get("batches_since_push") {
        lines.push(format!("batches_since_push: {n}"));
    }
    if let Some(p) = v.get("last_push").and_then(|p| p.as_str()) {
        lines.push(format!("last_push: {p}"));
    }
}
