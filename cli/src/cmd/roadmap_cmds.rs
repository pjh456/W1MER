//! Roadmap commands: `set task`, `defer`, `re-rank`, and the task `list` view.

use anyhow::{bail, Result};
use std::path::Path;

use crate::schema::Schema;
use crate::util::{write_atomic, PLANNING_DIR};
use crate::wstore;

/// The Effect cell holds the first-sentence conclusion only; the full data
/// belongs in the row's Doc document. Same budget as `roadmap trim`.
const EFFECT_MAX_CHARS: usize = 240;

pub fn roadmap_path(cwd: &Path) -> std::path::PathBuf {
    cwd.join(PLANNING_DIR).join("ROADMAP.md")
}

/// Current ROADMAP status of one task row, if it exists.
pub fn task_status(cwd: &Path, id: &str) -> Option<String> {
    let text = std::fs::read_to_string(roadmap_path(cwd)).ok()?;
    crate::roadmap::all_rows(&text)
        .into_iter()
        .find(|r| r.id == id)
        .map(|r| r.status().to_string())
}

fn task_open_states(schema: &Schema) -> &[String] {
    schema
        .types
        .get("task")
        .map(|t| t.open_states.as_slice())
        .unwrap_or(&[])
}

fn task_closed_states(schema: &Schema) -> &[String] {
    schema
        .types
        .get("task")
        .map(|t| t.closed_states.as_slice())
        .unwrap_or(&[])
}

pub struct SetTaskArgs<'a> {
    pub id: &'a str,
    pub state: Option<&'a str>,
    pub effect: Option<&'a str>,
    pub section: Option<&'a str>,
    pub register_if_missing: bool,
    pub title: Option<&'a str>,
    pub doc: Option<&'a str>,
    /// Close ancestors whose descendants are now all finished.
    pub auto_close: bool,
}

/// Close every ancestor whose whole subtree has just become finished.
///
/// Rule (same as the roadmap-surgery plan): a parent closes as `reviewed` when
/// every descendant is `reviewed`, otherwise as `done`. The walk continues
/// upward so nested epics collapse in one call. Ancestors with any open
/// descendant stop the walk. Returns the new text plus what was closed.
pub fn auto_close_ancestors(
    text: &str,
    id: &str,
    zh: bool,
    open_states: &[String],
) -> Result<(String, Vec<(String, String)>)> {
    let mut text = text.to_string();
    let mut closed = Vec::new();
    let mut current = id.to_string();
    while let Some((parent, _)) = current.rsplit_once('.') {
        let parent = parent.to_string();
        let rows = crate::roadmap::all_rows(&text);
        let Some(parent_row) = rows.iter().find(|r| r.id == parent) else {
            // A skipped level must not stop the walk: an existing grandparent
            // may still need closing.
            current = parent;
            continue;
        };
        if !parent_row.is_open_in(open_states) {
            current = parent;
            continue;
        }
        let prefix = format!("{parent}.");
        let descendants: Vec<&crate::roadmap::TaskRow> =
            rows.iter().filter(|r| r.id.starts_with(&prefix)).collect();
        if descendants.is_empty() || descendants.iter().any(|r| r.is_open_in(open_states)) {
            break;
        }
        let all_reviewed = descendants.iter().all(|r| r.status() == "reviewed");
        let state = if all_reviewed { "reviewed" } else { "done" };
        let effect = parent_row.cells[4].clone();
        let note = if zh {
            "子任务全部关闭，自动收尾"
        } else {
            "all subtasks closed; auto-closed"
        };
        let effect = if effect.is_empty() {
            note.to_string()
        } else if effect.contains(note) {
            effect
        } else {
            format!("{effect}；{note}")
        };
        text = crate::roadmap::set_row(&text, &parent, Some(state), Some(&effect), None, None)?;
        closed.push((parent.clone(), state.to_string()));
        current = parent;
    }
    Ok((text, closed))
}

/// Reopen every closed ancestor when a descendant becomes active again.
///
/// Keeps the invariant "a closed parent has no open descendants" true from
/// both directions; otherwise a reviewer moving a child to `issue` silently
/// leaves the ledger inconsistent (and `doctor` complains later).
pub fn auto_reopen_ancestors(
    text: &str,
    id: &str,
    zh: bool,
    open_states: &[String],
) -> Result<(String, Vec<String>)> {
    let mut text = text.to_string();
    let mut reopened = Vec::new();
    let mut current = id.to_string();
    while let Some((parent, _)) = current.rsplit_once('.') {
        let parent = parent.to_string();
        let rows = crate::roadmap::all_rows(&text);
        let Some(row) = rows.iter().find(|r| r.id == parent) else {
            // Ids may skip a level (a parent row was archived or never
            // created); keep walking to the next ancestor instead of
            // abandoning the whole chain.
            current = parent;
            continue;
        };
        if row.is_open_in(open_states) {
            // An already-open ancestor must not stop the walk: a closed
            // grandparent above it is still inconsistent.
            current = parent;
            continue;
        }
        let effect = row.cells[4].clone();
        let note = if zh {
            "子项重新打开，父项随动恢复"
        } else {
            "descendant reopened; parent reopened"
        };
        let effect = if effect.is_empty() {
            note.to_string()
        } else if effect.contains(note) {
            effect
        } else {
            format!("{effect}；{note}")
        };
        text = crate::roadmap::set_row(&text, &parent, Some("todo"), Some(&effect), None, None)?;
        reopened.push(parent.clone());
        current = parent;
    }
    Ok((text, reopened))
}

pub fn run_set_task(cwd: &Path, schema: &Schema, args: &SetTaskArgs<'_>) -> Result<()> {
    if let Some(effect) = args.effect {
        let n = effect.chars().count();
        if n > EFFECT_MAX_CHARS {
            bail!(
                "effect is {n} chars (max {EFFECT_MAX_CHARS}); \
                 数据写进 Doc 文档，effect 只留首句结论"
            );
        }
    }
    if args.state.is_none()
        && args.effect.is_none()
        && args.doc.is_none()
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

    // The pre-change state names the move in the nested repo's commit message.
    let old_state = task_status(cwd, args.id);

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
            .or_else(|| crate::roadmap::first_section(&text))
            .unwrap_or_else(|| "perf".to_string());
        let title = args
            .title
            .map(str::to_string)
            .unwrap_or_else(|| format!("task {}", args.id));
        let doc = args.doc.unwrap_or("—");
        text = crate::roadmap::insert_row(&text, args.id, &title, doc, &section)?;
        println!("registered task {} in ROADMAP.md  [{section}]", args.id);
    }

    // `roadmap::set_row` is pure domain logic; the CLI reports the move here.
    let old_section = if args.section.is_some() {
        crate::roadmap::row_section(&text, args.id)
    } else {
        None
    };
    text = crate::roadmap::set_row(
        &text,
        args.id,
        args.state,
        args.effect,
        args.section,
        args.doc,
    )?;
    if let (Some(target), Some(old)) = (args.section, old_section.as_deref()) {
        if old != target {
            println!("task {}: moved {old} -> {target}", args.id);
        }
    }

    let mut auto_closed = Vec::new();
    let now_closed = crate::roadmap::all_rows(&text)
        .into_iter()
        .find(|r| r.id == args.id)
        .map(|r| tdef.is_closed_state(r.status()))
        .unwrap_or(false);
    if args.auto_close {
        if now_closed {
            let (next, closed) =
                auto_close_ancestors(&text, args.id, schema.zh(), &tdef.open_states)?;
            text = next;
            auto_closed = closed;
        } else {
            let (next, reopened) =
                auto_reopen_ancestors(&text, args.id, schema.zh(), &tdef.open_states)?;
            text = next;
            for id in &reopened {
                println!("reopened {id} -> todo (a descendant is active again)");
            }
        }
    }

    write_atomic(&road, &text)?;
    for (id, state) in &auto_closed {
        println!("auto-closed {id} -> {state} (all descendants closed)");
    }

    let cells = crate::roadmap::all_rows(&text)
        .into_iter()
        .find(|r| r.id == args.id)
        .map(|r| r.cells)
        .unwrap_or_default();
    if cells.len() == 5 {
        println!("task {}: state={} effect={}", args.id, cells[2], cells[4]);
    }
    let change = match (args.state, args.section) {
        (Some(new_state), _) => format!("{}→{}", old_state.as_deref().unwrap_or("none"), new_state),
        (None, Some(sec)) => format!("section→{sec}"),
        (None, None) if args.effect.is_some() => "effect".to_string(),
        (None, None) if args.doc.is_some() => "doc".to_string(),
        (None, None) => "register".to_string(),
    };
    wstore::commit(cwd, &format!("set: {} {}", args.id, change));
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
    wstore::commit(cwd, &format!("defer: {id} →{n}"));
    Ok(())
}

pub fn run_re_rank(cwd: &Path, schema: &Schema) -> Result<()> {
    let road = roadmap_path(cwd);
    if !road.exists() {
        bail!(".w1mer/ROADMAP.md missing (run 'w1mer init')");
    }
    let _guard = crate::state::lock(cwd)?;
    let text = std::fs::read_to_string(&road)?;
    let (text, moves) = crate::roadmap::re_rank_with_states(
        &text,
        task_open_states(schema),
        task_closed_states(schema),
    );
    write_atomic(&road, &text)?;
    let moved = moves.len();
    if moves.is_empty() {
        println!("no changes");
    } else {
        for (section, order) in moves {
            println!("{section}: {}", order.join(", "));
        }
    }
    wstore::commit(cwd, &format!("re-rank: {moved} section(s) reordered"));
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

/// Task rows in the human `list` view.
///
/// The default line is the read-budget form: id, state, and the title cut
/// to 60 characters, plus the defer marker only when the counter is
/// non-zero. `full` restores the old view with the star marker, the defer
/// column on every row and untruncated titles.
pub fn print_tasks(
    cwd: &Path,
    schema: &Schema,
    shown: &[&str],
    include_frozen: bool,
    full: bool,
) -> Result<()> {
    let road = roadmap_path(cwd);
    if !road.exists() {
        return Ok(());
    }
    let text = std::fs::read_to_string(&road)?;
    let rows = crate::roadmap::ordered_rows(
        &text,
        include_frozen,
        &schema.frozen_sections,
        task_open_states(schema),
    );
    let rows: Vec<_> = rows
        .into_iter()
        .filter(|r| shown.contains(&r.status()))
        .collect();
    if rows.is_empty() {
        return Ok(());
    }
    println!("\n[task]");
    let open_states = task_open_states(schema);
    let mut starred = false;
    for row in rows {
        let star = full && !starred && row.is_open_in(open_states);
        if star {
            starred = true;
        }
        println!("{}", task_line(&row, full, star));
    }
    Ok(())
}

/// One `list` line for a task row.
///
/// Steps:
///
/// - default view: id, state and the title cut to 60 characters; the defer
///   marker is appended only for a non-zero counter — a `defer=0` on every
///   row is noise;
/// - full view: star marker, id, state, the defer column on every row and
///   the untruncated title.
fn task_line(row: &crate::roadmap::TaskRow, full: bool, star: bool) -> String {
    if !full {
        let line = format!(
            "  {:<8} {:<10} {}",
            row.id,
            row.status(),
            crate::util::truncate_chars(row.title(), 60)
        );
        if row.defer() == 0 {
            line
        } else {
            format!("{line}  defer={}", row.defer())
        }
    } else {
        format!(
            "  {:<2} {:<8} {:<10} defer={:<2} {}",
            if star { "*" } else { "" },
            row.id,
            row.status(),
            row.defer(),
            row.title()
        )
    }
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
    let open_states = task_open_states(schema);
    let rows = crate::roadmap::ordered_rows(&text, false, &schema.frozen_sections, open_states);
    let open_ids: Vec<String> = rows
        .iter()
        .filter(|r| r.is_open_in(open_states))
        .map(|r| r.id.clone())
        .collect();
    Ok(rows
        .into_iter()
        .filter(|r| r.is_open_in(open_states))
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
    let open_states = task_open_states(schema);
    let rows = crate::roadmap::ordered_rows(&text, false, &schema.frozen_sections, open_states);
    let open: Vec<&crate::roadmap::TaskRow> =
        rows.iter().filter(|r| r.is_open_in(open_states)).collect();
    Ok(open
        .iter()
        .filter(|r| {
            let prefix = format!("{}.", r.id);
            open.iter().any(|o| o.id.starts_with(&prefix))
        })
        .map(|r| r.id.clone())
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema::Schema;

    fn scaffold() -> tempfile::TempDir {
        let tmp = tempfile::tempdir().unwrap();
        crate::cmd::init::run(tmp.path()).unwrap();
        tmp
    }

    fn set_args<'a>(id: &'a str, effect: Option<&'a str>) -> SetTaskArgs<'a> {
        SetTaskArgs {
            id,
            state: None,
            effect,
            section: None,
            register_if_missing: false,
            title: None,
            doc: None,
            auto_close: false,
        }
    }

    fn row_with_defer(id: &str, defer: &str) -> crate::roadmap::TaskRow {
        crate::roadmap::TaskRow {
            section: "perf".into(),
            id: id.into(),
            cells: vec![
                "任务标题".into(),
                "—".into(),
                "todo".into(),
                defer.into(),
                String::new(),
            ],
            raw_len: 5,
        }
    }

    #[test]
    fn default_list_hides_zero_defer_and_shows_nonzero() {
        let zero = task_line(&row_with_defer("01", "0"), false, false);
        assert!(!zero.contains("defer"), "{zero}");
        let one = task_line(&row_with_defer("02", "1"), false, false);
        assert!(one.contains("defer=1"), "{one}");
        // --full keeps the defer column on every row.
        assert!(task_line(&row_with_defer("01", "0"), true, false).contains("defer=0"));
        assert!(task_line(&row_with_defer("02", "1"), true, false).contains("defer=1"));
    }

    #[test]
    fn effect_over_240_is_rejected_and_the_limit_passes() {
        let tmp = scaffold();
        let cwd = tmp.path();
        run_set_task(
            cwd,
            &Schema::load(cwd).unwrap(),
            &SetTaskArgs {
                id: "01",
                state: None,
                effect: None,
                section: None,
                register_if_missing: true,
                title: Some("测试任务"),
                doc: None,
                auto_close: false,
            },
        )
        .unwrap();
        let long = "效".repeat(241);
        let err = run_set_task(
            cwd,
            &Schema::load(cwd).unwrap(),
            &set_args("01", Some(&long)),
        )
        .unwrap_err();
        assert!(err.to_string().contains("数据写进 Doc 文档"), "{err}");
        let ok = "效".repeat(240);
        run_set_task(cwd, &Schema::load(cwd).unwrap(), &set_args("01", Some(&ok))).unwrap();
        let text = std::fs::read_to_string(roadmap_path(cwd)).unwrap();
        assert!(text.contains(&ok), "{text}");
    }
}
