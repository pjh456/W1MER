//! Task commands over `.w1mer/tasks/`: `set task`, `defer`, `re-rank`, and
//! the task `list` view.
//!
//! Every task is a directory with a `task.toml` (see the `tasks` module);
//! a state change rewrites only the task files it actually touches. The
//! nested-repo commit message keeps the `<verb>: <object> <change>` form.

use anyhow::{bail, Result};
use std::path::Path;

use crate::schema::Schema;
use crate::tasks::{self, Task};
use crate::wstore;

/// The Effect field holds the first-sentence conclusion only; the full data
/// belongs in the task's Doc document or body. Same budget as `roadmap trim`.
pub const EFFECT_MAX_CHARS: usize = 240;
/// Title budget: one conclusion-style line (same as `new` and `trim`).
pub const TITLE_MAX_CHARS: usize = 80;
/// Goal budget: at most 3 sentences.
pub const GOAL_MAX_SENTENCES: usize = 3;
/// Acceptance budget: each criterion at most 40 chars.
pub const ACCEPTANCE_MAX_CHARS: usize = 40;

pub fn roadmap_path(cwd: &Path) -> std::path::PathBuf {
    cwd.join(crate::util::PLANNING_DIR).join("ROADMAP.md")
}

/// Current state of one task (live tree first, archive as fallback).
pub fn task_status(cwd: &Path, id: &str) -> Option<String> {
    tasks::load_one(cwd, id).ok().flatten().map(|t| t.state)
}

fn task_open_states(schema: &Schema) -> &[String] {
    schema
        .types
        .get("task")
        .map(|t| t.open_states.as_slice())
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
    /// Replace the task's goal (max 3 sentences).
    pub goal: Option<&'a str>,
    /// Replace the acceptance criteria when non-empty (each item max 40
    /// chars).
    pub acceptance: Vec<String>,
}

/// Close every ancestor whose whole subtree has just become finished.
///
/// Rule: a parent closes as `reviewed` when every descendant is
/// `reviewed`, otherwise as `done`. The walk continues upward so nested
/// epics collapse in one call. Ancestors with any open descendant stop the
/// walk. Mutates the loaded task list in place; the caller saves the files
/// of the returned ids.
pub fn auto_close_ancestors(
    tasks: &mut [Task],
    id: &str,
    zh: bool,
    open_states: &[String],
) -> Vec<(String, String)> {
    let mut closed = Vec::new();
    let mut current = id.to_string();
    while let Some((parent, _)) = current.rsplit_once('.') {
        let parent = parent.to_string();
        let Some(idx) = tasks.iter().position(|t| t.id == parent) else {
            // A skipped level must not stop the walk: an existing grandparent
            // may still need closing.
            current = parent;
            continue;
        };
        if !tasks[idx].is_open_in(open_states) {
            current = parent;
            continue;
        }
        let prefix = format!("{parent}.");
        let has_desc = tasks.iter().any(|t| t.id.starts_with(&prefix));
        let any_open = tasks
            .iter()
            .any(|t| t.id.starts_with(&prefix) && t.is_open_in(open_states));
        if !has_desc || any_open {
            break;
        }
        let all_reviewed = tasks
            .iter()
            .filter(|t| t.id.starts_with(&prefix))
            .all(|t| t.state == "reviewed");
        let state = if all_reviewed { "reviewed" } else { "done" };
        let note = if zh {
            "子任务全部关闭，自动收尾"
        } else {
            "all subtasks closed; auto-closed"
        };
        let p = &mut tasks[idx];
        let effect = if p.effect.is_empty() {
            note.to_string()
        } else if p.effect.contains(note) {
            p.effect.clone()
        } else {
            format!("{}；{note}", p.effect)
        };
        p.state = state.to_string();
        p.effect = effect;
        closed.push((parent.clone(), state.to_string()));
        current = parent;
    }
    closed
}

/// Reopen every closed ancestor when a descendant becomes active again.
///
/// Keeps the invariant "a closed parent has no open descendants" true from
/// both directions. Mutates the loaded task list in place; the caller saves
/// the files of the returned ids.
pub fn auto_reopen_ancestors(
    tasks: &mut [Task],
    id: &str,
    zh: bool,
    open_states: &[String],
) -> Vec<String> {
    let mut reopened = Vec::new();
    let mut current = id.to_string();
    while let Some((parent, _)) = current.rsplit_once('.') {
        let parent = parent.to_string();
        let Some(idx) = tasks.iter().position(|t| t.id == parent) else {
            // Ids may skip a level (a parent was archived or never
            // created); keep walking to the next ancestor.
            current = parent;
            continue;
        };
        if tasks[idx].is_open_in(open_states) {
            // An already-open ancestor must not stop the walk: a closed
            // grandparent above it is still inconsistent.
            current = parent;
            continue;
        }
        let note = if zh {
            "子项重新打开，父项随动恢复"
        } else {
            "descendant reopened; parent reopened"
        };
        let p = &mut tasks[idx];
        let effect = if p.effect.is_empty() {
            note.to_string()
        } else if p.effect.contains(note) {
            p.effect.clone()
        } else {
            format!("{}；{note}", p.effect)
        };
        p.state = "todo".to_string();
        p.effect = effect;
        reopened.push(parent.clone());
        current = parent;
    }
    reopened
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
    if let Some(title) = args.title {
        let n = title.chars().count();
        if n > TITLE_MAX_CHARS {
            bail!("title is {n} chars (max {TITLE_MAX_CHARS})");
        }
    }
    // The goal/acceptance budgets, same pipeline as title/effect: the
    // structured fields stay short, the full text lives in `body`.
    if let Some(goal) = args.goal {
        let n = tasks::goal_sentences(goal);
        if n > GOAL_MAX_SENTENCES {
            bail!("goal is {n} sentences (max {GOAL_MAX_SENTENCES})");
        }
    }
    for item in &args.acceptance {
        let n = item.chars().count();
        if n > ACCEPTANCE_MAX_CHARS {
            bail!("acceptance item is {n} chars (max {ACCEPTANCE_MAX_CHARS}): {item}");
        }
    }
    if args.state.is_none()
        && args.effect.is_none()
        && args.doc.is_none()
        && !args.register_if_missing
        && args.section.is_none()
        && args.goal.is_none()
        && args.acceptance.is_empty()
    {
        bail!("provide --state, --effect, --section, and/or --register-if-missing for tasks");
    }
    let tdef = schema.type_def("task")?;
    if let Some(state) = args.state {
        if !tdef.states.is_empty() && !tdef.states.iter().any(|s| s == state) {
            bail!("state '{state}' not in [{}]", tdef.states.join(", "));
        }
    }
    let _guard = crate::state::lock(cwd)?;
    let mut all = tasks::load_all(cwd)?;
    let mut touched: Vec<std::path::PathBuf> = Vec::new();

    // The pre-change state names the move in the nested repo's commit message.
    let old_state = all
        .iter()
        .find(|t| t.id == args.id)
        .map(|t| t.state.clone());

    if !all.iter().any(|t| t.id == args.id) {
        if !args.register_if_missing {
            bail!("task {} not found in tasks/", args.id);
        }
        if !all.is_empty() && !args.id.chars().all(|c| c.is_ascii_digit() || c == '.') {
            bail!(
                "task id '{}' is not a valid hierarchical id (e.g. 05, 05.1)",
                args.id
            );
        }
        let section = args
            .section
            .map(str::to_string)
            .or_else(|| schema.default_str("set", "section"))
            .or_else(|| tasks::section_order(cwd).into_iter().next())
            .unwrap_or_else(|| "perf".to_string());
        let title = args
            .title
            .map(str::to_string)
            .unwrap_or_else(|| format!("task {}", args.id));
        let task = Task::new(args.id, &section, &title, args.doc.unwrap_or("—"));
        tasks::save(cwd, &task)?;
        touched.push(tasks::file_for(cwd, &task.id));
        all.push(task);
        all.sort_by_key(|t| crate::roadmap::id_key(&t.id));
        println!("registered task {} in tasks/  [{section}]", args.id);
    }

    let idx = all.iter().position(|t| t.id == args.id).unwrap();
    let old_section = all[idx].section.clone();
    if let Some(s) = args.state {
        all[idx].state = s.to_string();
    }
    if let Some(e) = args.effect {
        all[idx].effect = e.to_string();
    }
    if let Some(d) = args.doc {
        all[idx].doc = d.to_string();
    }
    if let Some(s) = args.section {
        if s != old_section {
            all[idx].section = s.to_string();
            if tasks::ensure_section(cwd, s) {
                touched.push(tasks::sections_path(cwd));
            }
        }
    }
    if let Some(g) = args.goal {
        all[idx].goal = g.to_string();
    }
    if !args.acceptance.is_empty() {
        all[idx].acceptance = args.acceptance.clone();
    }
    let moved_section = args.section.is_some() && args.section != Some(old_section.as_str());
    tasks::save(cwd, &all[idx])?;
    touched.push(tasks::file_for(cwd, &all[idx].id));
    let (new_state, new_effect) = (all[idx].state.clone(), all[idx].effect.clone());

    if args.auto_close {
        if tdef.is_closed_state(&new_state) {
            let auto_closed =
                auto_close_ancestors(&mut all, args.id, schema.zh(), &tdef.open_states);
            for (id, state) in &auto_closed {
                println!("auto-closed {id} -> {state} (all descendants closed)");
                if let Some(t) = all.iter().find(|t| &t.id == id) {
                    tasks::save(cwd, t)?;
                    touched.push(tasks::file_for(cwd, &t.id));
                }
            }
        } else {
            let reopened = auto_reopen_ancestors(&mut all, args.id, schema.zh(), &tdef.open_states);
            for id in &reopened {
                println!("reopened {id} -> todo (a descendant is active again)");
                if let Some(t) = all.iter().find(|t| t.id == *id) {
                    tasks::save(cwd, t)?;
                    touched.push(tasks::file_for(cwd, &t.id));
                }
            }
        }
    }

    if moved_section {
        println!(
            "task {}: moved {} -> {}",
            args.id,
            old_section,
            args.section.unwrap()
        );
    }
    println!("task {}: state={new_state} effect={new_effect}", args.id);

    let change = match (args.state, args.section) {
        (Some(new_state), _) => format!("{}→{}", old_state.as_deref().unwrap_or("none"), new_state),
        (None, Some(sec)) => format!("section→{sec}"),
        (None, None) if args.effect.is_some() => "effect".to_string(),
        (None, None) if args.doc.is_some() => "doc".to_string(),
        (None, None) if args.goal.is_some() => "goal".to_string(),
        (None, None) if !args.acceptance.is_empty() => "acceptance".to_string(),
        (None, None) => "register".to_string(),
    };
    wstore::commit_paths(cwd, &format!("set: {} {}", args.id, change), &touched);
    Ok(())
}

pub fn run_defer(cwd: &Path, id: &str) -> Result<()> {
    let _guard = crate::state::lock(cwd)?;
    let mut task = tasks::load_one(cwd, id)?
        .ok_or_else(|| anyhow::anyhow!("task {id} not found in tasks/"))?;
    task.defer += 1;
    let n = task.defer;
    tasks::save(cwd, &task)?;
    let path = tasks::file_for(cwd, &task.id);
    println!("task {id}: defer -> {n}");
    wstore::commit_paths(cwd, &format!("defer: {id} →{n}"), &[path]);
    Ok(())
}

/// Re-rank on the task tree: the display order is computed (open by defer
/// desc, closed sink), so the only persistent part is resetting the defer
/// counter of closed tasks — a closed task is no longer competing for a slot.
pub fn run_re_rank(cwd: &Path, schema: &Schema) -> Result<()> {
    let _guard = crate::state::lock(cwd)?;
    let tdef = schema.type_def("task")?;
    let all = tasks::load_all(cwd)?;
    let mut touched: Vec<std::path::PathBuf> = Vec::new();
    let mut reset = 0usize;
    for mut t in all {
        if tdef.is_closed_state(&t.state) && t.defer != 0 {
            t.defer = 0;
            tasks::save(cwd, &t)?;
            touched.push(tasks::file_for(cwd, &t.id));
            reset += 1;
        }
    }
    if reset == 0 {
        println!("no changes");
    } else {
        println!("re-rank: reset defer on {reset} closed task(s)");
        wstore::commit_paths(
            cwd,
            &format!("re-rank: reset defer on {reset} closed task(s)"),
            &touched,
        );
    }
    Ok(())
}

/// `--all` or any of the state flags; default `todo` + `issue`. `--all`
/// covers every state the schema declares, so custom states appear too.
pub fn shown_states(
    schema: &Schema,
    all: bool,
    todo: bool,
    done: bool,
    issue: bool,
    reviewed: bool,
) -> Vec<String> {
    if all {
        return schema
            .types
            .get("task")
            .map(|t| t.states.clone())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| {
                vec![
                    "todo".to_string(),
                    "done".to_string(),
                    "reviewed".to_string(),
                    "issue".to_string(),
                ]
            });
    }
    let mut out: Vec<String> = Vec::new();
    for (flag, name) in [
        (todo, "todo"),
        (done, "done"),
        (issue, "issue"),
        (reviewed, "reviewed"),
    ] {
        if flag {
            out.push(name.to_string());
        }
    }
    if out.is_empty() {
        out = vec!["todo".to_string(), "issue".to_string()];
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
    shown: &[String],
    include_frozen: bool,
    full: bool,
) -> Result<()> {
    let all = tasks::load_all(cwd)?;
    if all.is_empty() {
        return Ok(());
    }
    let open_states = task_open_states(schema);
    let rows = tasks::ordered(
        all,
        include_frozen,
        &schema.frozen_sections,
        open_states,
        &tasks::section_order(cwd),
    );
    let rows: Vec<Task> = rows
        .into_iter()
        .filter(|t| shown.iter().any(|s| s == &t.state))
        .collect();
    if rows.is_empty() {
        return Ok(());
    }
    println!("\n[task]");
    let mut starred = false;
    for t in &rows {
        let star = full && !starred && t.is_open_in(open_states);
        if star {
            starred = true;
        }
        println!("{}", task_line(t, full, star));
    }
    Ok(())
}

/// One `list` line for a task.
///
/// Steps:
///
/// - default view: id, state and the title cut to 60 characters; the defer
///   marker is appended only for a non-zero counter — a `defer=0` on every
///   row is noise;
/// - full view: star marker, id, state, the defer column on every row and
///   the untruncated title.
fn task_line(t: &Task, full: bool, star: bool) -> String {
    if !full {
        let line = format!(
            "  {:<8} {:<10} {}",
            t.id,
            t.state,
            crate::util::truncate_chars(&t.title, 60)
        );
        if t.defer == 0 {
            line
        } else {
            format!("{line}  defer={}", t.defer)
        }
    } else {
        format!(
            "  {:<2} {:<8} {:<10} defer={:<2} {}",
            if star { "*" } else { "" },
            t.id,
            t.state,
            t.defer,
            t.title
        )
    }
}

/// Open tasks that are leaves (no open descendants).
///
/// An epic with open children must not be dispatched to an implementer:
/// the children are the actual units of work. `next` picks from this list;
/// `list` still shows every row so the epic stays visible.
pub fn open_leaves(cwd: &Path, schema: &Schema) -> Result<Vec<Task>> {
    let all = tasks::load_all(cwd)?;
    let open_states = task_open_states(schema);
    let rows = tasks::ordered(
        all,
        false,
        &schema.frozen_sections,
        open_states,
        &tasks::section_order(cwd),
    );
    let open_ids: Vec<String> = rows
        .iter()
        .filter(|t| t.is_open_in(open_states))
        .map(|t| t.id.clone())
        .collect();
    Ok(rows
        .into_iter()
        .filter(|t| t.is_open_in(open_states))
        .filter(|t| {
            let prefix = format!("{}.", t.id);
            !open_ids.iter().any(|id| id.starts_with(&prefix))
        })
        .collect())
}

/// Top schedulable task (open leaf), if any.
pub fn top_pick(cwd: &Path, schema: &Schema) -> Result<Option<Task>> {
    Ok(open_leaves(cwd, schema)?.into_iter().next())
}

/// The `n`-th schedulable task (open leaf), skipping the first.
pub fn nth_open(cwd: &Path, schema: &Schema, n: usize) -> Result<Option<Task>> {
    Ok(open_leaves(cwd, schema)?.into_iter().nth(n))
}

/// Open epics (they have open descendants) that the scheduler skipped.
pub fn open_epics(cwd: &Path, schema: &Schema) -> Result<Vec<String>> {
    let all = tasks::load_all(cwd)?;
    let open_states = task_open_states(schema);
    let rows = tasks::ordered(
        all,
        false,
        &schema.frozen_sections,
        open_states,
        &tasks::section_order(cwd),
    );
    let open: Vec<&Task> = rows.iter().filter(|t| t.is_open_in(open_states)).collect();
    Ok(open
        .iter()
        .filter(|t| {
            let prefix = format!("{}.", t.id);
            open.iter().any(|o| o.id.starts_with(&prefix))
        })
        .map(|t| t.id.clone())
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
            goal: None,
            acceptance: Vec::new(),
        }
    }

    fn register(cwd: &Path, id: &str, title: &str) {
        run_set_task(
            cwd,
            &Schema::load(cwd).unwrap(),
            &SetTaskArgs {
                id,
                state: None,
                effect: None,
                section: None,
                register_if_missing: true,
                title: Some(title),
                doc: None,
                auto_close: false,
                goal: None,
                acceptance: Vec::new(),
            },
        )
        .unwrap();
    }

    fn snapshot_tree(cwd: &Path) -> std::collections::BTreeMap<String, String> {
        let root = cwd.join(".w1mer/tasks");
        let mut out = std::collections::BTreeMap::new();
        fn walk(
            dir: &std::path::Path,
            root: &std::path::Path,
            out: &mut std::collections::BTreeMap<String, String>,
        ) {
            for e in std::fs::read_dir(dir).unwrap() {
                let p = e.unwrap().path();
                if p.is_dir() {
                    walk(&p, root, out);
                } else {
                    let rel = p.strip_prefix(root).unwrap().to_string_lossy().to_string();
                    out.insert(rel, std::fs::read_to_string(&p).unwrap());
                }
            }
        }
        if root.is_dir() {
            walk(&root, &root, &mut out);
        }
        out
    }

    #[test]
    fn default_list_hides_zero_defer_and_shows_nonzero() {
        let t = |defer: i64| Task {
            id: "01".into(),
            state: "todo".into(),
            section: "perf".into(),
            defer,
            doc: "—".into(),
            title: "任务标题".into(),
            effect: String::new(),
            body: String::new(),
            goal: String::new(),
            acceptance: Vec::new(),
        };
        let zero = task_line(&t(0), false, false);
        assert!(!zero.contains("defer"), "{zero}");
        let one = task_line(&t(1), false, false);
        assert!(one.contains("defer=1"), "{one}");
        // --full keeps the defer column on every row.
        assert!(task_line(&t(0), true, false).contains("defer=0"));
        assert!(task_line(&t(1), true, false).contains("defer=1"));
    }

    #[test]
    fn effect_over_240_is_rejected_and_the_limit_passes() {
        let tmp = scaffold();
        let cwd = tmp.path();
        register(cwd, "01", "测试任务");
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
        let task = tasks::load_one(cwd, "01").unwrap().unwrap();
        assert_eq!(task.effect, ok);
    }

    #[test]
    fn goal_and_acceptance_round_trip_with_their_budgets() {
        let tmp = scaffold();
        let cwd = tmp.path();
        register(cwd, "01", "测试任务");
        // A goal of 4 sentences is rejected; 3 pass.
        let err = run_set_task(
            cwd,
            &Schema::load(cwd).unwrap(),
            &SetTaskArgs {
                id: "01",
                state: None,
                effect: None,
                section: None,
                register_if_missing: false,
                title: None,
                doc: None,
                auto_close: false,
                goal: Some("甲。乙。丙。丁。"),
                acceptance: Vec::new(),
            },
        )
        .unwrap_err();
        assert!(err.to_string().contains("4 sentences"), "{err}");
        // An acceptance item over 40 chars is rejected with its length.
        let err = run_set_task(
            cwd,
            &Schema::load(cwd).unwrap(),
            &SetTaskArgs {
                id: "01",
                state: None,
                effect: None,
                section: None,
                register_if_missing: false,
                title: None,
                doc: None,
                auto_close: false,
                goal: None,
                acceptance: vec!["条".repeat(41)],
            },
        )
        .unwrap_err();
        assert!(err.to_string().contains("41 chars"), "{err}");
        // The passing values round-trip through task.toml.
        run_set_task(
            cwd,
            &Schema::load(cwd).unwrap(),
            &SetTaskArgs {
                id: "01",
                state: None,
                effect: None,
                section: None,
                register_if_missing: false,
                title: None,
                doc: None,
                auto_close: false,
                goal: Some("目标一句。目标两句。"),
                acceptance: vec!["验收一条 ≤40 字".to_string(), "验收二条".to_string()],
            },
        )
        .unwrap();
        let t = tasks::load_one(cwd, "01").unwrap().unwrap();
        assert_eq!(t.goal, "目标一句。目标两句。");
        assert_eq!(t.acceptance, vec!["验收一条 ≤40 字", "验收二条"]);
        // The fields survive a re-read of the file (serde round-trip).
        let raw = std::fs::read_to_string(cwd.join(".w1mer/tasks/01/task.toml")).unwrap();
        assert!(raw.contains("goal = "), "{raw}");
        assert!(raw.contains("acceptance = "), "{raw}");
    }

    #[test]
    fn set_state_touches_only_the_one_task_file() {
        let tmp = scaffold();
        let cwd = tmp.path();
        register(cwd, "01", "甲");
        register(cwd, "02", "乙");
        run_set_task(
            cwd,
            &Schema::load(cwd).unwrap(),
            &SetTaskArgs {
                id: "02",
                state: Some("done"),
                effect: None,
                section: None,
                register_if_missing: false,
                title: None,
                doc: None,
                auto_close: false,
                goal: None,
                acceptance: Vec::new(),
            },
        )
        .unwrap();
        let before = snapshot_tree(cwd);
        run_set_task(
            cwd,
            &Schema::load(cwd).unwrap(),
            &SetTaskArgs {
                id: "01",
                state: Some("done"),
                effect: None,
                section: None,
                register_if_missing: false,
                title: None,
                doc: None,
                auto_close: false,
                goal: None,
                acceptance: Vec::new(),
            },
        )
        .unwrap();
        let after = snapshot_tree(cwd);
        assert_eq!(after.len(), before.len());
        let changed: Vec<&String> = before
            .iter()
            .filter(|(k, v)| after.get(*k) != Some(v))
            .map(|(k, _)| k)
            .collect();
        assert_eq!(changed, vec!["01/task.toml"], "only one file may change");
    }

    #[test]
    fn nested_ids_land_in_nested_directories_and_evidence_survives() {
        let tmp = scaffold();
        let cwd = tmp.path();
        register(cwd, "204", "父");
        register(cwd, "204.1.1", "孙");
        assert!(cwd.join(".w1mer/tasks/204/task.toml").is_file());
        assert!(cwd.join(".w1mer/tasks/204/1/1/task.toml").is_file());
        // A sidecar evidence/ dir is the protocol's; the CLI never touches it.
        let probe = cwd.join(".w1mer/tasks/204/evidence/probe.txt");
        std::fs::create_dir_all(probe.parent().unwrap()).unwrap();
        std::fs::write(&probe, "probe output").unwrap();
        run_set_task(
            cwd,
            &Schema::load(cwd).unwrap(),
            &SetTaskArgs {
                id: "204",
                state: Some("issue"),
                effect: None,
                section: None,
                register_if_missing: false,
                title: None,
                doc: None,
                auto_close: false,
                goal: None,
                acceptance: Vec::new(),
            },
        )
        .unwrap();
        assert_eq!(std::fs::read_to_string(&probe).unwrap(), "probe output");
        let t = tasks::load_one(cwd, "204.1.1").unwrap().unwrap();
        assert_eq!(t.state, "todo");
    }
}
