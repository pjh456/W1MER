//! Roadmap commands: `set task`, `defer`, `re-rank`, and the task `list` view.

use anyhow::{bail, Result};
use std::path::Path;

use crate::schema::Schema;
use crate::util::{write_atomic, PLANNING_DIR};

pub fn roadmap_path(cwd: &Path) -> std::path::PathBuf {
    cwd.join(PLANNING_DIR).join("ROADMAP.md")
}

pub struct SetTaskArgs<'a> {
    pub id: &'a str,
    pub state: Option<&'a str>,
    pub effect: Option<&'a str>,
    pub section: Option<&'a str>,
    pub register_if_missing: bool,
    pub title: Option<&'a str>,
    pub doc: Option<&'a str>,
}

pub fn run_set_task(cwd: &Path, schema: &Schema, args: &SetTaskArgs<'_>) -> Result<()> {
    if args.state.is_none()
        && args.effect.is_none()
        && !args.register_if_missing
        && args.section.is_none()
    {
        bail!("provide --state, --effect, --section, and/or --register-if-missing for task rows");
    }
    let tdef = schema.type_def("task")?;
    if let Some(state) = args.state {
        if !tdef.states.is_empty() && !tdef.states.iter().any(|s| s == state) {
            bail!("state '{state}' not in [{}]", tdef.states.join(", "));
        }
    }
    let road = roadmap_path(cwd);
    if !road.exists() {
        bail!(".w1mer/ROADMAP.md missing (run 'w1mer init')");
    }
    let _guard = crate::state::lock(cwd)?;
    let mut text = std::fs::read_to_string(&road)?;

    let exists = crate::roadmap::task_ids(&text).contains(&args.id.to_string());
    if !exists {
        if !args.register_if_missing {
            bail!("task {} not found in ROADMAP.md", args.id);
        }
        if !crate::roadmap::task_ids(&text).is_empty()
            && !args.id.chars().all(|c| c.is_ascii_digit() || c == '.')
        {
            bail!(
                "task id '{}' is not a valid hierarchical id (e.g. 05, 05.1)",
                args.id
            );
        }
        let section = args
            .section
            .map(str::to_string)
            .or_else(|| schema.default_str("set", "section"))
            .unwrap_or_else(|| "perf".to_string());
        let title = args
            .title
            .map(str::to_string)
            .unwrap_or_else(|| format!("task {}", args.id));
        let doc = args.doc.unwrap_or("—");
        text = crate::roadmap::insert_row(&text, args.id, &title, doc, &section)?;
        println!("registered task {} in ROADMAP.md  [{section}]", args.id);
    }

    text = crate::roadmap::set_row(&text, args.id, args.state, args.effect, args.section)?;
    write_atomic(&road, &text)?;

    let cells = crate::roadmap::all_rows(&text)
        .into_iter()
        .find(|r| r.id == args.id)
        .map(|r| r.cells)
        .unwrap_or_default();
    if cells.len() == 5 {
        println!("task {}: state={} effect={}", args.id, cells[2], cells[4]);
    }
    Ok(())
}

pub fn run_defer(cwd: &Path, id: &str) -> Result<()> {
    let road = roadmap_path(cwd);
    if !road.exists() {
        bail!(".w1mer/ROADMAP.md missing (run 'w1mer init')");
    }
    let _guard = crate::state::lock(cwd)?;
    let text = std::fs::read_to_string(&road)?;
    let (text, n) = crate::roadmap::defer_row(&text, id)?;
    write_atomic(&road, &text)?;
    println!("task {id}: defer -> {n}");
    Ok(())
}

pub fn run_re_rank(cwd: &Path) -> Result<()> {
    let road = roadmap_path(cwd);
    if !road.exists() {
        bail!(".w1mer/ROADMAP.md missing (run 'w1mer init')");
    }
    let _guard = crate::state::lock(cwd)?;
    let text = std::fs::read_to_string(&road)?;
    let (text, moves) = crate::roadmap::re_rank(&text);
    write_atomic(&road, &text)?;
    if moves.is_empty() {
        println!("no changes");
    } else {
        for (section, order) in moves {
            println!("{section}: {}", order.join(", "));
        }
    }
    Ok(())
}

/// `--all` or any of the four state flags; default `todo` + `issue`.
pub fn shown_states(
    all: bool,
    todo: bool,
    done: bool,
    issue: bool,
    reviewed: bool,
) -> Vec<&'static str> {
    if all {
        return vec!["todo", "done", "reviewed", "issue"];
    }
    let mut out = Vec::new();
    if todo {
        out.push("todo");
    }
    if done {
        out.push("done");
    }
    if issue {
        out.push("issue");
    }
    if reviewed {
        out.push("reviewed");
    }
    if out.is_empty() {
        out = vec!["todo", "issue"];
    }
    out
}

pub fn print_tasks(
    cwd: &Path,
    schema: &Schema,
    shown: &[&str],
    include_frozen: bool,
) -> Result<()> {
    let road = roadmap_path(cwd);
    if !road.exists() {
        return Ok(());
    }
    let text = std::fs::read_to_string(&road)?;
    let rows = crate::roadmap::ordered_rows(&text, include_frozen, &schema.frozen_sections);
    let rows: Vec<_> = rows
        .into_iter()
        .filter(|r| shown.contains(&r.status()))
        .collect();
    if rows.is_empty() {
        return Ok(());
    }
    println!("\n[task]");
    let mut starred = false;
    for row in rows {
        let star = if !starred && row.is_open() {
            starred = true;
            "*"
        } else {
            ""
        };
        println!(
            "  {:<2} {:<8} {:<10} defer={:<2} {}",
            star,
            row.id,
            row.status(),
            row.defer(),
            row.title()
        );
    }
    Ok(())
}

/// Open task rows that are leaves (no open descendants).
///
/// An epic row with open children must not be dispatched to an implementer:
/// the children are the actual units of work. `next` picks from this list;
/// `list` still shows every row so the epic stays visible.
pub fn open_leaves(cwd: &Path, schema: &Schema) -> Result<Vec<crate::roadmap::TaskRow>> {
    let road = roadmap_path(cwd);
    if !road.exists() {
        return Ok(Vec::new());
    }
    let text = std::fs::read_to_string(&road)?;
    let rows = crate::roadmap::ordered_rows(&text, false, &schema.frozen_sections);
    let open_ids: Vec<String> = rows
        .iter()
        .filter(|r| r.is_open())
        .map(|r| r.id.clone())
        .collect();
    Ok(rows
        .into_iter()
        .filter(|r| r.is_open())
        .filter(|r| {
            let prefix = format!("{}.", r.id);
            !open_ids.iter().any(|id| id.starts_with(&prefix))
        })
        .collect())
}

/// Top schedulable task (open leaf), if any.
pub fn top_pick(cwd: &Path, schema: &Schema) -> Result<Option<crate::roadmap::TaskRow>> {
    Ok(open_leaves(cwd, schema)?.into_iter().next())
}

/// The `n`-th schedulable task (open leaf), skipping the first.
pub fn nth_open(cwd: &Path, schema: &Schema, n: usize) -> Result<Option<crate::roadmap::TaskRow>> {
    Ok(open_leaves(cwd, schema)?.into_iter().nth(n))
}

/// Open epic rows (they have open descendants) that the scheduler skipped.
pub fn open_epics(cwd: &Path, schema: &Schema) -> Result<Vec<String>> {
    let road = roadmap_path(cwd);
    let Ok(text) = std::fs::read_to_string(road) else {
        return Ok(Vec::new());
    };
    let rows = crate::roadmap::ordered_rows(&text, false, &schema.frozen_sections);
    let open: Vec<&crate::roadmap::TaskRow> = rows.iter().filter(|r| r.is_open()).collect();
    Ok(open
        .iter()
        .filter(|r| {
            let prefix = format!("{}.", r.id);
            open.iter().any(|o| o.id.starts_with(&prefix))
        })
        .map(|r| r.id.clone())
        .collect())
}
