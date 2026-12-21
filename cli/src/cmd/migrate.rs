//! `w1mer roadmap migrate`: the one-time split of the ROADMAP tables into
//! the nested task tree.
//!
//! Every table row of `ROADMAP.md` (open and recently closed alike) becomes
//! a `tasks/<segments>/task.toml`; `ROADMAP_ARCHIVE.md` becomes the mirror
//! tree under `tasks_archive/`. The Markdown files stay exactly as they are:
//! they are export views from 0.5.0 on, and this is the only place their
//! table format is parsed.
//!
//! Steps:
//!
//! - parse both tables; live rows win over archive rows on a duplicate id;
//! - the Task cell goes into `body` in full, `title` keeps the first
//!   sentence (capped at 80 chars), `effect`/`doc`/`state`/`defer` copy over;
//! - a missing ancestor level gets a synthesized task file (open, section
//!   inherited), so every level of the tree materializes;
//! - existing task files are skipped, which makes a re-run a no-op;
//! - `sections.txt` takes the ROADMAP marker order when it is absent;
//! - surviving task-state fields are stripped from STATE.json.
//!
//! After the writes every migrated row is verified against its task file:
//! title, state, effect and doc must all be findable there.

use anyhow::{bail, Result};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use crate::schema::Schema;
use crate::tasks::{self, Task};
use crate::util::{write_atomic, PLANNING_DIR};
use crate::wstore;

pub fn run(cwd: &Path, schema: &Schema) -> Result<()> {
    let _guard = crate::state::lock(cwd)?;

    let live_path = cwd.join(PLANNING_DIR).join("ROADMAP.md");
    let live_text = std::fs::read_to_string(&live_path)
        .map_err(|e| anyhow::anyhow!("{} unreadable: {e}", live_path.display()))?;
    let arch_path = cwd.join(PLANNING_DIR).join("ROADMAP_ARCHIVE.md");
    let arch_text = std::fs::read_to_string(&arch_path).unwrap_or_default();

    // Section order: the live markers first, archive-only sections after.
    let mut section_order: Vec<String> = crate::roadmap::sections(&live_text)
        .into_iter()
        .map(|s| s.name)
        .collect();
    for name in archive_headings(&arch_text) {
        if !section_order.contains(&name) {
            section_order.push(name);
        }
    }

    let task_def = schema.types.get("task");
    let legal_state = |state: &str| match task_def {
        Some(t) if !t.states.is_empty() => t.states.iter().any(|s| s == state),
        _ => true,
    };

    // (task, target root, source row) for every row this run writes.
    let mut written: Vec<(Task, PathBuf)> = Vec::new();
    let mut touched: Vec<PathBuf> = Vec::new();
    let mut synthesized = BTreeSet::new();
    let mut migrated = 0usize;
    let mut skipped = 0usize;

    for (text, root) in [
        (live_text.as_str(), tasks::dir(cwd)),
        (arch_text.as_str(), tasks::archive_dir(cwd)),
    ] {
        for row in rows_by_section(text) {
            if !legal_state(row.status()) {
                eprintln!(
                    "warning: {} has state {:?}, not in the schema's task states",
                    row.id,
                    row.status()
                );
            }
            let dest = tasks::file_under(&root, &row.id);
            // A file an earlier row synthesized for its missing ancestor is
            // a placeholder: the row's own data overwrites it. Any other
            // existing file means the row was migrated before.
            if dest.is_file() && !is_placeholder(&dest) {
                skipped += 1;
                continue;
            }
            let task = task_from_row(&row);
            // A missing ancestor level materializes too, in the row's own
            // tree (an archive row's ancestors belong to the archive tree):
            // walk the prefixes nearest-first so the section comes from the
            // closest row.
            let mut prefix = row.id.clone();
            while let Some((parent, _)) = prefix.rsplit_once('.') {
                prefix = parent.to_string();
                let exists = tasks::file_for(cwd, &prefix).is_file()
                    || tasks::file_under(&tasks::archive_dir(cwd), &prefix).is_file()
                    || synthesized.contains(&prefix);
                if exists {
                    continue;
                }
                let ancestor = Task {
                    id: prefix.clone(),
                    state: "todo".to_string(),
                    section: row.section.clone(),
                    defer: 0,
                    doc: "—".to_string(),
                    title: String::new(),
                    effect: String::new(),
                    body: String::new(),
                    goal: String::new(),
                    acceptance: Vec::new(),
                };
                write_task(&root, &ancestor)?;
                touched.push(tasks::file_under(&root, &ancestor.id));
                synthesized.insert(prefix.clone());
            }
            write_task(&root, &task)?;
            touched.push(dest.clone());
            written.push((task, dest));
            migrated += 1;
        }
    }

    if !section_order.is_empty() && !tasks::sections_path(cwd).exists() {
        tasks::write_section_order(cwd, &section_order)?;
        touched.push(tasks::sections_path(cwd));
    }

    // STATE.json: the task-state fields it may still carry moved here.
    let mut st = crate::state::load(cwd)?;
    let stripped = crate::state::strip_task_fields(&mut st);
    if stripped > 0 {
        crate::state::save_locked(cwd, &mut st)?;
        touched.push(crate::state::state_path(cwd));
    }

    // Zero loss: every row written this run must be findable in its file.
    for (task, dest) in &written {
        let text = std::fs::read_to_string(dest)?;
        for field in [&task.title, &task.state, &task.effect, &task.doc] {
            if !field.is_empty() && !text.contains(field) {
                bail!("zero-loss violation: {} lost {field:?}", dest.display());
            }
        }
        let body = tasks::read_file(dest)?.body;
        if !body.contains(task.title.split('。').next().unwrap_or("")) && !task.title.is_empty() {
            bail!("zero-loss violation: {} lost its title", dest.display());
        }
    }

    println!(
        "migrated {migrated} task(s) into {} ({skipped} already present, {} synthesized ancestor(s), {stripped} STATE.json field(s) stripped)",
        tasks::dir(cwd).display(),
        synthesized.len()
    );
    wstore::commit_paths(
        cwd,
        &format!("migrate: {migrated} tasks from the ROADMAP tables"),
        &touched,
    );
    Ok(())
}

/// One table row as a task: the Task cell in full goes to `body`, `title`
/// keeps the first sentence (capped), the other cells copy over verbatim.
fn task_from_row(row: &crate::roadmap::TaskRow) -> Task {
    let (sent, _) = crate::cmd::trim::split_first_sentence(row.title());
    let title = if sent.chars().count() <= crate::cmd::trim::TASK_MAX_CHARS {
        sent.to_string()
    } else {
        sent.chars()
            .take(crate::cmd::trim::TASK_MAX_CHARS)
            .collect()
    };
    Task {
        id: row.id.clone(),
        state: row.status().to_string(),
        section: row.section.clone(),
        defer: row.defer(),
        doc: row.doc().to_string(),
        title,
        effect: row.cells[4].clone(),
        body: row.title().to_string(),
        goal: String::new(),
        acceptance: Vec::new(),
    }
}

/// Write one task under an explicit tree root (`tasks/` or `tasks_archive/`).
fn write_task(root: &Path, task: &Task) -> Result<()> {
    let path = tasks::file_under(root, &task.id);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    write_atomic(&path, &tasks::render(task)?)
}

/// Rows of one table file. The marker-based parser wins when the file
/// carries `<!-- w1mer:task:<name> -->` markers; the archive a project
/// wrote by hand may instead use `## <name>` headings with no markers, so
/// the heading form is the fallback.
fn rows_by_section(text: &str) -> Vec<crate::roadmap::TaskRow> {
    let marked = crate::roadmap::all_rows(text);
    if !marked.is_empty() {
        return marked;
    }
    let mut out = Vec::new();
    let mut section = String::from("-");
    for line in text.lines() {
        if let Some(name) = line.strip_prefix("## ") {
            section = name.trim().to_string();
            continue;
        }
        if let Some((id, cells, raw_len)) = crate::roadmap::parse_row(line) {
            out.push(crate::roadmap::TaskRow {
                section: section.clone(),
                id,
                cells,
                raw_len,
            });
        }
    }
    out
}

/// The `## <name>` headings of a heading-based archive, in file order.
fn archive_headings(text: &str) -> Vec<String> {
    text.lines()
        .filter_map(|line| line.strip_prefix("## "))
        .map(|name| name.trim().to_string())
        .collect()
}

/// A task file an earlier row synthesized for its missing ancestor: every
/// content field empty. Such a file is a placeholder the row's own data
/// overwrites; any real content means the task was migrated before.
fn is_placeholder(path: &Path) -> bool {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|text| toml::from_str::<Task>(&text).ok())
        .map(|t| t.title.is_empty() && t.body.is_empty() && t.effect.is_empty())
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cmd::roadmap_cmds::{run_set_task, SetTaskArgs};
    use crate::schema::Schema;

    fn scaffold_with_roadmap(rows: &str) -> tempfile::TempDir {
        let tmp = tempfile::tempdir().unwrap();
        let cwd = tmp.path();
        crate::cmd::init::run(cwd).unwrap();
        // The scaffold's ROADMAP.md template is replaced by the fixture.
        // Data rows follow the marker directly: `roadmap::sections` reads
        // the contiguous row block after each marker (no table header in
        // the sections, same as the migrated OxideJS layout).
        std::fs::write(
            cwd.join(".w1mer/ROADMAP.md"),
            format!("# Fixture — Roadmap\n\n<!-- w1mer:task:bug -->\n{rows}"),
        )
        .unwrap();
        tmp
    }

    #[test]
    fn migrate_splits_rows_materializes_ancestors_and_is_idempotent() {
        let tmp = scaffold_with_roadmap(
            "| 204 | 父任务。细节很长。 | detail/204.md | done | 0 |\n\
             | 204.1 | 子任务 | review/R_204.md | todo | 2 |\n\
             | 300.2 | 缺祖先行 | — | todo | 0 |\n",
        );
        let cwd = tmp.path();
        let before = std::fs::read_to_string(cwd.join(".w1mer/ROADMAP.md")).unwrap();

        run(cwd, &Schema::load(cwd).unwrap()).unwrap();

        // Every level materialized, including the synthesized ancestor 300.
        assert!(cwd.join(".w1mer/tasks/204/task.toml").is_file());
        assert!(cwd.join(".w1mer/tasks/204/1/task.toml").is_file());
        assert!(cwd.join(".w1mer/tasks/300/task.toml").is_file());
        assert!(cwd.join(".w1mer/tasks/300/2/task.toml").is_file());
        let parent = tasks::load_one(cwd, "204").unwrap().unwrap();
        assert_eq!(parent.state, "done");
        assert_eq!(parent.title, "父任务。");
        assert_eq!(parent.body, "父任务。细节很长。");
        let synth = tasks::load_one(cwd, "300").unwrap().unwrap();
        assert_eq!(synth.state, "todo");
        assert_eq!(synth.section, "bug");
        // The markdown view is untouched.
        assert_eq!(
            std::fs::read_to_string(cwd.join(".w1mer/ROADMAP.md")).unwrap(),
            before
        );

        // A second run is a no-op: nothing new is written.
        run(cwd, &Schema::load(cwd).unwrap()).unwrap();
        assert_eq!(tasks::load_all(cwd).unwrap().len(), 4);

        // Changing the parent's state touches only the parent's file.
        run_set_task(
            cwd,
            &Schema::load(cwd).unwrap(),
            &SetTaskArgs {
                id: "204",
                state: Some("todo"),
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
        let child = tasks::load_one(cwd, "204.1").unwrap().unwrap();
        assert_eq!(child.state, "todo", "the child file was untouched");
    }

    #[test]
    fn archive_rows_land_in_tasks_archive_and_live_wins_duplicates() {
        let tmp = tempfile::tempdir().unwrap();
        let cwd = tmp.path();
        crate::cmd::init::run(cwd).unwrap();
        std::fs::write(
            cwd.join(".w1mer/ROADMAP.md"),
            "<!-- w1mer:task:bug -->\n\
             | 11 | 现任务 | detail/11.md | todo | 0 |\n",
        )
        .unwrap();
        std::fs::write(
            cwd.join(".w1mer/ROADMAP_ARCHIVE.md"),
            "<!-- w1mer:task:done -->\n\
             | 11 | 旧任务 | detail/11-old.md | done | 0 | 旧效果 |\n\
             | 12 | 归档任务 | detail/12.md | reviewed | 0 | 效果在第五列 |\n",
        )
        .unwrap();

        run(cwd, &Schema::load(cwd).unwrap()).unwrap();

        // The live row won the duplicate id; the archive row was skipped.
        let t11 = tasks::load_one(cwd, "11").unwrap().unwrap();
        assert_eq!(t11.title, "现任务");
        assert_eq!(t11.doc, "detail/11.md");
        // The archive tree holds its own task.
        let arch_path = cwd.join(".w1mer/tasks_archive/12/task.toml");
        assert!(arch_path.is_file());
        let t12: Task = toml::from_str(&std::fs::read_to_string(&arch_path).unwrap()).unwrap();
        assert_eq!(t12.state, "reviewed");
        assert_eq!(t12.effect, "效果在第五列");
    }

    #[test]
    fn a_later_row_overwrites_the_placeholder_its_descendant_synthesized() {
        // 231.14.2.2 comes first: it synthesizes 231.14.2 and 231 as
        // placeholders; the rows for 231.14.2 and 231 follow and must
        // overwrite them with their own data.
        let tmp = scaffold_with_roadmap(
            "| 231.14.2.2 | leaf | — | todo | 0 |\n\
             | 231.14.2 | mid | — | todo | 0 |\n\
             | 231 | root | — | todo | 0 |\n",
        );
        let cwd = tmp.path();
        run(cwd, &Schema::load(cwd).unwrap()).unwrap();
        let root = tasks::load_one(cwd, "231").unwrap().unwrap();
        assert_eq!(root.title, "root");
        assert_eq!(root.body, "root");
        let mid = tasks::load_one(cwd, "231.14.2").unwrap().unwrap();
        assert_eq!(mid.title, "mid");
        let leaf = tasks::load_one(cwd, "231.14.2.2").unwrap().unwrap();
        assert_eq!(leaf.title, "leaf");
    }

    #[test]
    fn a_heading_based_archive_migrates_without_markers() {
        // An archive written with `## <name>` headings and no markers.
        let tmp = tempfile::tempdir().unwrap();
        let cwd = tmp.path();
        crate::cmd::init::run(cwd).unwrap();
        std::fs::write(cwd.join(".w1mer/ROADMAP.md"), "<!-- w1mer:task:bug -->\n").unwrap();
        std::fs::write(
            cwd.join(".w1mer/ROADMAP_ARCHIVE.md"),
            "# Archive\n\n## perf\n\n\
             | # | Task | Doc | Status | Defer | Effect |\n\
             |---|---|---|---|---|---|\n\
             | 77 | heading task | — | done | 0 | done effect |\n",
        )
        .unwrap();

        run(cwd, &Schema::load(cwd).unwrap()).unwrap();

        let t = tasks::load_one(cwd, "77").unwrap().unwrap();
        assert_eq!(t.section, "perf");
        assert_eq!(t.state, "done");
        assert_eq!(t.effect, "done effect");
        assert!(cwd.join(".w1mer/tasks_archive/77/task.toml").is_file());
    }

    #[test]
    fn state_json_task_fields_are_stripped() {
        let tmp = scaffold_with_roadmap("| 05 | 任务 | — | todo | 0 |\n");
        let cwd = tmp.path();
        let state_path = cwd.join(".w1mer/STATE.json");
        // init does not create STATE.json; write the ledger with legacy
        // task fields directly.
        std::fs::write(
            &state_path,
            r#"{"version":1,"current":null,"tasks":{"05":{"type":"main","base":"abc","state":"done","effect":"实测","section":"bug","defer":1,"doc":"detail/x.md"}}}"#,
        )
        .unwrap();

        run(cwd, &Schema::load(cwd).unwrap()).unwrap();

        let after: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&state_path).unwrap()).unwrap();
        let entry = &after["tasks"]["05"];
        assert_eq!(entry["base"], "abc", "runtime fields survive");
        assert!(entry.get("state").is_none());
        assert!(entry.get("effect").is_none());
        assert!(entry.get("defer").is_none());
    }
}
