//! `w1mer archive`: keep the working set small.
//!
//! The task tree and the batch ledger otherwise grow without bound (OxideJS
//! reached 415 KB / 197 KB), and every `list` or `status` call pays for it.
//! Closed task subtrees move from `tasks/` to `tasks_archive/` as whole
//! directories; old ledger entries move to `STATE_ARCHIVE.json`. Ids are
//! never reused, so the next-id scan reads both trees.

use anyhow::{bail, Result};
use std::collections::BTreeSet;
use std::path::Path;

use crate::schema::Schema;
use crate::state;
use crate::tasks::{self, Task};
use crate::util::{now_iso, write_atomic, PLANNING_DIR};
use crate::wstore;

pub struct ArchiveArgs {
    pub keep_recent: usize,
    pub dry_run: bool,
}

pub fn archive_path(cwd: &Path) -> std::path::PathBuf {
    tasks::archive_dir(cwd)
}

pub fn state_archive_path(cwd: &Path) -> std::path::PathBuf {
    cwd.join(PLANNING_DIR).join("STATE_ARCHIVE.json")
}

pub fn run(cwd: &Path, schema: &Schema, args: &ArchiveArgs) -> Result<()> {
    // Hold the lock across the whole read-modify-write: a concurrent
    // `new task` / `set task` must not be overwritten by the archive moves.
    let _guard = state::lock(cwd)?;
    let task_def = schema.types.get("task");
    let is_open = |t: &Task| {
        task_def
            .map(|d| d.is_open_state(&t.state))
            .unwrap_or(matches!(t.state.as_str(), "todo" | "issue"))
    };
    let is_closed = |t: &Task| {
        task_def
            .map(|d| d.is_closed_state(&t.state))
            .unwrap_or(matches!(t.state.as_str(), "done" | "reviewed"))
    };

    let all = tasks::load_all(cwd)?;
    let open: BTreeSet<String> = all
        .iter()
        .filter(|t| is_open(t))
        .map(|t| t.id.clone())
        .collect();

    // A closed task is archivable when no descendant is still open.
    let archivable: BTreeSet<String> = all
        .iter()
        .filter(|t| is_closed(t))
        .filter(|t| {
            let prefix = format!("{}.", t.id);
            !open.iter().any(|id| id.starts_with(&prefix))
        })
        .map(|t| t.id.clone())
        .collect();

    // Move whole subtrees: the roots are the archivable tasks without an
    // archivable ancestor, so a closed tree lands in the archive as one
    // directory (an earlier archived child below it merges in).
    let roots: Vec<String> = archivable
        .iter()
        .filter(|id| {
            !archivable
                .iter()
                .any(|a| a.as_str() != id.as_str() && id.starts_with(&format!("{a}.")))
        })
        .cloned()
        .collect();

    let archived_tasks: usize = roots
        .iter()
        .map(|id| count_tree(cwd, id))
        .sum::<Result<usize>>()?;

    // Ledger: keep the most recently ended N closed entries in STATE.json.
    let mut st = state::load(cwd)?;
    let mut closed: Vec<(String, String)> = st
        .tasks
        .iter()
        .filter(|(id, e)| e.end.is_some() && Some(id.as_str()) != st.current.as_deref())
        .map(|(id, e)| (e.ended.clone().unwrap_or_default(), id.clone()))
        .collect();
    closed.sort_by(|a, b| b.0.cmp(&a.0));
    let to_archive: Vec<String> = closed
        .into_iter()
        .skip(args.keep_recent)
        .map(|(_, id)| id)
        .collect();

    if args.dry_run {
        println!(
            "would archive {} task tree(s) ({archived_tasks} task file(s)) into {} and {} ledger entr{} into {}",
            roots.len(),
            archive_path(cwd).display(),
            to_archive.len(),
            if to_archive.len() == 1 { "y" } else { "ies" },
            state_archive_path(cwd).display()
        );
        return Ok(());
    }

    let mut touched: Vec<std::path::PathBuf> = Vec::new();
    for id in &roots {
        let src = tasks::tree_under(&tasks::dir(cwd), id);
        let dst = tasks::tree_under(&tasks::archive_dir(cwd), id);
        tasks::move_tree(&src, &dst)?;
        touched.push(src);
        touched.push(dst);
    }

    if !to_archive.is_empty() {
        let path = state_archive_path(cwd);
        let mut archived: serde_json::Value = std::fs::read_to_string(&path)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_else(|| serde_json::json!({"version": 1, "tasks": {}}));
        let tasks_map = archived
            .get_mut("tasks")
            .and_then(|v| v.as_object_mut())
            .expect("archive shape");
        for id in &to_archive {
            if let Some(entry) = st.tasks.remove(id) {
                tasks_map.insert(id.clone(), serde_json::to_value(&entry)?);
            }
        }
        archived["updated"] = serde_json::Value::String(now_iso());
        write_atomic(&path, &(serde_json::to_string_pretty(&archived)? + "\n"))?;
        touched.push(path);
        state::save_locked(cwd, &mut st)?;
        touched.push(state::state_path(cwd));
    }

    let mut change = format!("{} closed task tree(s)", roots.len());
    if !to_archive.is_empty() {
        change.push_str(&format!(", {} ledger entries", to_archive.len()));
    }
    wstore::commit_paths(cwd, &format!("archive: {change}"), &touched);

    println!(
        "archived {} task tree(s) ({archived_tasks} task file(s)); moved {} ledger entr{}",
        roots.len(),
        to_archive.len(),
        if to_archive.len() == 1 { "y" } else { "ies" }
    );
    Ok(())
}

/// The number of `task.toml` files under one task tree (the root included).
fn count_tree(cwd: &Path, id: &str) -> Result<usize> {
    let root = tasks::tree_under(&tasks::dir(cwd), id);
    if !root.is_dir() {
        bail!("task tree missing: {}", root.display());
    }
    let mut n = 0usize;
    let mut stack = vec![root];
    while let Some(d) = stack.pop() {
        for entry in std::fs::read_dir(&d)? {
            let p = entry?.path();
            if p.is_dir() {
                stack.push(p);
            } else if p.file_name().and_then(|f| f.to_str()) == Some(tasks::TASK_FILE) {
                n += 1;
            }
        }
    }
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cmd::roadmap_cmds::{run_set_task, SetTaskArgs};
    use crate::schema::Schema;

    fn register(cwd: &Path, id: &str, state: Option<&str>) {
        run_set_task(
            cwd,
            &Schema::load(cwd).unwrap(),
            &SetTaskArgs {
                id,
                state,
                effect: None,
                section: None,
                register_if_missing: true,
                title: Some("任务"),
                doc: None,
                auto_close: true,
                goal: None,
                acceptance: Vec::new(),
            },
        )
        .unwrap();
    }

    #[test]
    fn archive_moves_the_whole_closed_subtree() {
        let tmp = tempfile::tempdir().unwrap();
        let cwd = tmp.path();
        crate::cmd::init::run(cwd).unwrap();
        // 204 closed with two closed children; 300 stays open.
        register(cwd, "204", Some("done"));
        register(cwd, "204.1", Some("done"));
        register(cwd, "204.2", Some("reviewed"));
        register(cwd, "300", None);

        run(
            cwd,
            &Schema::load(cwd).unwrap(),
            &ArchiveArgs {
                keep_recent: 20,
                dry_run: false,
            },
        )
        .unwrap();

        // The whole 204 tree moved; 300 stayed.
        assert!(!cwd.join(".w1mer/tasks/204").exists());
        assert!(cwd.join(".w1mer/tasks/300/task.toml").is_file());
        assert!(cwd.join(".w1mer/tasks_archive/204/task.toml").is_file());
        assert!(cwd.join(".w1mer/tasks_archive/204/1/task.toml").is_file());
        assert!(cwd.join(".w1mer/tasks_archive/204/2/task.toml").is_file());
        // The archived task still resolves (list --id / show fall back).
        let t = tasks::load_one(cwd, "204.1").unwrap().unwrap();
        assert_eq!(t.state, "done");
    }

    #[test]
    fn archive_later_merges_into_an_existing_archived_tree() {
        let tmp = tempfile::tempdir().unwrap();
        let cwd = tmp.path();
        crate::cmd::init::run(cwd).unwrap();
        // The child closes while the parent stays open (no auto-close here:
        // it would collapse the parent too early).
        run_set_task(
            cwd,
            &Schema::load(cwd).unwrap(),
            &SetTaskArgs {
                id: "400",
                state: None,
                effect: None,
                section: None,
                register_if_missing: true,
                title: Some("父"),
                doc: None,
                auto_close: false,
                goal: None,
                acceptance: Vec::new(),
            },
        )
        .unwrap();
        run_set_task(
            cwd,
            &Schema::load(cwd).unwrap(),
            &SetTaskArgs {
                id: "400.1",
                state: Some("done"),
                effect: None,
                section: None,
                register_if_missing: true,
                title: Some("子"),
                doc: None,
                auto_close: false,
                goal: None,
                acceptance: Vec::new(),
            },
        )
        .unwrap();

        let args = ArchiveArgs {
            keep_recent: 20,
            dry_run: false,
        };
        // First run: only the closed child moves; the parent stays.
        run(cwd, &Schema::load(cwd).unwrap(), &args).unwrap();
        assert!(cwd.join(".w1mer/tasks_archive/400/1/task.toml").is_file());
        assert!(cwd.join(".w1mer/tasks/400/task.toml").is_file());

        // The parent closes; its tree merges onto the archived child.
        run_set_task(
            cwd,
            &Schema::load(cwd).unwrap(),
            &SetTaskArgs {
                id: "400",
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
        run(cwd, &Schema::load(cwd).unwrap(), &args).unwrap();

        assert!(cwd.join(".w1mer/tasks_archive/400/task.toml").is_file());
        assert!(cwd.join(".w1mer/tasks_archive/400/1/task.toml").is_file());
        assert!(!cwd.join(".w1mer/tasks/400").exists());
    }
}
