//! `.w1mer/tasks/`: the task fact source since 0.5.0.
//!
//! One directory per task id; every level of the tree materializes a
//! `task.toml`. The id is the path segments joined by dots, so the layout is
//! bidirectionally derivable: `204.1.1` lives at `tasks/204/1/1/task.toml`,
//! a top-level task `34` at `tasks/34/task.toml`. A task directory may hold
//! any sidecar files (the `evidence/` convention keeps probe outputs next to
//! their task); the CLI only ever reads and writes `task.toml`.
//!
//! `ROADMAP.md` and `ROADMAP_ARCHIVE.md` are export views of this tree now:
//! their table format is parsed only by `w1mer roadmap migrate`.
//!
//! Subdividing a task means adding a subdirectory to the parent; the parent
//! file needs no edit, because the parent is a task of its own with its own
//! state/effect (auto-closing the last open child depends on the parent node
//! existing at every level).

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

use crate::util::{write_atomic, PLANNING_DIR};

pub const TASKS_DIR: &str = "tasks";
pub const ARCHIVE_DIR: &str = "tasks_archive";
pub const TASK_FILE: &str = "task.toml";
/// Section display order, one name per line, under `tasks/`.
pub const SECTIONS_FILE: &str = "sections.txt";

/// The task-state fields STATE.json carried before 0.5.0; `migrate` moves
/// any surviving ones into the task files and strips them from the ledger.
pub const STATE_TASK_FIELDS: [&str; 5] = ["state", "effect", "section", "defer", "doc"];

/// One task: the TOML keys of `task.toml`. `body` holds the full task
/// text; `title` is the first-sentence conclusion (max 80 chars), `effect`
/// the first-sentence measured effect (max 240 chars). `goal` (max 3
/// sentences) and `acceptance` (each item max 40 chars) are optional
/// structured fields; `body` stays the compatibility carrier.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Task {
    pub id: String,
    #[serde(default = "default_state")]
    pub state: String,
    #[serde(default)]
    pub section: String,
    #[serde(default)]
    pub defer: i64,
    #[serde(default)]
    pub doc: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub effect: String,
    #[serde(default)]
    pub body: String,
    /// Goal statement: at most 3 sentences.
    #[serde(default)]
    pub goal: String,
    /// Acceptance criteria: each item at most 40 chars.
    #[serde(default)]
    pub acceptance: Vec<String>,
}

/// Sentence count of a goal: split on 。！？!? and count the non-empty
/// segments; an empty goal is 0 sentences.
pub fn goal_sentences(goal: &str) -> usize {
    goal.split(['。', '！', '？', '!', '?'])
        .filter(|s| !s.trim().is_empty())
        .count()
}

fn default_state() -> String {
    "todo".to_string()
}

impl Task {
    pub fn new(id: &str, section: &str, title: &str, doc: &str) -> Self {
        Task {
            id: id.to_string(),
            state: "todo".to_string(),
            section: section.to_string(),
            defer: 0,
            doc: doc.to_string(),
            title: title.to_string(),
            effect: String::new(),
            body: String::new(),
            goal: String::new(),
            acceptance: Vec::new(),
        }
    }

    /// Schema-aware openness: an empty `open_states` keeps the built-in set.
    pub fn is_open_in(&self, open_states: &[String]) -> bool {
        if open_states.is_empty() {
            matches!(self.state.as_str(), "todo" | "issue")
        } else {
            open_states.iter().any(|s| s == &self.state)
        }
    }

    /// The parent id (`204.1` -> `204`), when the id has more than one level.
    pub fn parent_id(&self) -> Option<String> {
        self.id
            .rsplit_once('.')
            .map(|(parent, _)| parent.to_string())
    }
}

/// A `task.toml` found by a directory walk: the path-derived id plus the
/// nearest ancestor task id (the path prefix), for the graph's parent edges.
#[derive(Debug, Clone)]
pub struct TaskFile {
    pub id: String,
    pub path: PathBuf,
    pub parent: Option<String>,
}

// ---------------------------------------------------------------------------
// Paths
// ---------------------------------------------------------------------------

pub fn dir(cwd: &Path) -> PathBuf {
    cwd.join(PLANNING_DIR).join(TASKS_DIR)
}

pub fn archive_dir(cwd: &Path) -> PathBuf {
    cwd.join(PLANNING_DIR).join(ARCHIVE_DIR)
}

/// The task directory of an id under `root`: `root/<segments...>`.
pub fn tree_under(root: &Path, id: &str) -> PathBuf {
    let mut p = root.to_path_buf();
    for seg in id.split('.') {
        p.push(seg);
    }
    p
}

pub fn file_under(root: &Path, id: &str) -> PathBuf {
    tree_under(root, id).join(TASK_FILE)
}

pub fn file_for(cwd: &Path, id: &str) -> PathBuf {
    file_under(&dir(cwd), id)
}

/// A `tasks/`-relative path (`204/1/task.toml`) back to the id (`204.1`).
pub fn id_from_rel(rel: &str) -> String {
    let stem = rel
        .strip_suffix(&format!("/{TASK_FILE}"))
        .unwrap_or(rel.strip_prefix(TASK_FILE).unwrap_or(rel));
    stem.split('/')
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(".")
}

// ---------------------------------------------------------------------------
// Read / write
// ---------------------------------------------------------------------------

/// Parse one `task.toml`; the id is canonical from the path (the segments
/// below the scan root, dotted), the file's own `id` key is informational.
pub fn read_file(path: &Path) -> Result<Task> {
    let text =
        std::fs::read_to_string(path).with_context(|| format!("cannot read {}", path.display()))?;
    let mut task: Task =
        toml::from_str(&text).with_context(|| format!("cannot parse {}", path.display()))?;
    task.id = path_id(path);
    Ok(task)
}

/// The dotted id of a `task.toml`: the path segments below the scan root,
/// joined by dots. The root is the nearest ancestor named `tasks` or
/// `tasks_archive`.
fn path_id(path: &Path) -> String {
    let mut segs: Vec<String> = Vec::new();
    let mut cur = path.parent();
    while let Some(d) = cur {
        let name = d.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if name == TASKS_DIR || name == ARCHIVE_DIR {
            break;
        }
        if let Some(seg) = d.file_name().and_then(|n| n.to_str()) {
            segs.push(seg.to_string());
        }
        cur = d.parent();
    }
    segs.reverse();
    segs.join(".")
}

/// Every `task.toml` under `root`, sorted by id pre-order.
pub fn walk_files(root: &Path) -> Result<Vec<TaskFile>> {
    let mut out = Vec::new();
    walk_into(root, None, &mut out)?;
    out.sort_by_key(|f| crate::roadmap::id_key(&f.id));
    Ok(out)
}

fn walk_into(root: &Path, ancestor: Option<String>, out: &mut Vec<TaskFile>) -> Result<()> {
    let entries = match std::fs::read_dir(root) {
        Ok(e) => e,
        Err(_) => return Ok(()),
    };
    let mut dirs: Vec<PathBuf> = Vec::new();
    let mut self_id: Option<String> = None;
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_file() && p.file_name().and_then(|n| n.to_str()) == Some(TASK_FILE) {
            self_id = Some(path_id(&p));
        }
        if p.is_dir() {
            dirs.push(p);
        }
    }
    dirs.sort();
    if let Some(id) = &self_id {
        out.push(TaskFile {
            id: id.clone(),
            path: root.join(TASK_FILE),
            parent: ancestor.clone(),
        });
    }
    let node_id = self_id.or(ancestor);
    for d in dirs {
        walk_into(&d, node_id.clone(), out)?;
    }
    Ok(())
}

/// The live task tree: `tasks/` only, sorted by id pre-order.
pub fn load_all(cwd: &Path) -> Result<Vec<Task>> {
    let files = walk_files(&dir(cwd))?;
    let mut out = Vec::with_capacity(files.len());
    for f in files {
        out.push(read_file(&f.path)?);
    }
    Ok(out)
}

/// Live plus archived task trees, sorted by id pre-order.
pub fn load_all_with_archive(cwd: &Path) -> Result<Vec<Task>> {
    let mut out = load_all(cwd)?;
    for f in walk_files(&archive_dir(cwd))? {
        out.push(read_file(&f.path)?);
    }
    out.sort_by_key(|t| crate::roadmap::id_key(&t.id));
    Ok(out)
}

/// One task by id: the live tree first, the archive as fallback.
pub fn load_one(cwd: &Path, id: &str) -> Result<Option<Task>> {
    let live = file_for(cwd, id);
    if live.is_file() {
        return Ok(Some(read_file(&live)?));
    }
    let arch = file_under(&archive_dir(cwd), id);
    if arch.is_file() {
        return Ok(Some(read_file(&arch)?));
    }
    Ok(None)
}

/// Write one task atomically to its `task.toml` (parents created).
pub fn save(cwd: &Path, task: &Task) -> Result<()> {
    let path = file_for(cwd, &task.id);
    write_atomic(&path, &render(task)?)
}

/// Serialize one task to TOML. Multi-line strings (effect/body) render as
/// TOML multi-line basic strings.
pub fn render(task: &Task) -> Result<String> {
    toml::to_string(task).context("cannot serialize task")
}

/// Every id the archive has ever issued: the live and archived task trees
/// plus the ids of the two legacy table files (pre-migration history).
pub fn known_ids(cwd: &Path) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for root in [dir(cwd), archive_dir(cwd)] {
        if let Ok(files) = walk_files(&root) {
            out.extend(files.into_iter().map(|f| f.id));
        }
    }
    for name in ["ROADMAP.md", "ROADMAP_ARCHIVE.md"] {
        if let Ok(text) = std::fs::read_to_string(cwd.join(PLANNING_DIR).join(name)) {
            out.extend(crate::roadmap::task_ids(&text));
        }
    }
    out.sort();
    out.dedup();
    out
}

// ---------------------------------------------------------------------------
// Section order
// ---------------------------------------------------------------------------

pub fn sections_path(cwd: &Path) -> PathBuf {
    dir(cwd).join(SECTIONS_FILE)
}

/// The section display order, from `tasks/sections.txt` (migrate seeds it
/// with the ROADMAP marker order; `set task --section` appends new names).
pub fn section_order(cwd: &Path) -> Vec<String> {
    std::fs::read_to_string(sections_path(cwd))
        .map(|text| {
            text.lines()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

pub fn write_section_order(cwd: &Path, order: &[String]) -> Result<()> {
    let text = format!("{}\n", order.join("\n"));
    write_atomic(&sections_path(cwd), &text)
}

/// Append an unknown section to the order file (no-op when known). Returns
/// whether the order file was written, so callers commit only real writes.
pub fn ensure_section(cwd: &Path, section: &str) -> bool {
    let mut order = section_order(cwd);
    if order.iter().any(|s| s == section) {
        return false;
    }
    order.push(section.to_string());
    write_section_order(cwd, &order).is_ok()
}

// ---------------------------------------------------------------------------
// Display order
// ---------------------------------------------------------------------------

/// Tasks in display order: sections in `sections.txt` order (unknown
/// sections alphabetically after), open tasks by (defer desc, id asc),
/// closed tasks below by id asc. Frozen sections drop unless included.
pub fn ordered(
    mut tasks: Vec<Task>,
    include_frozen: bool,
    frozen: &[String],
    open_states: &[String],
    sections: &[String],
) -> Vec<Task> {
    if !include_frozen && !frozen.is_empty() {
        tasks.retain(|t| !frozen.contains(&t.section));
    }
    let mut section_names: Vec<String> = sections.to_vec();
    for t in &tasks {
        if !section_names.contains(&t.section) {
            section_names.push(t.section.clone());
        }
    }
    section_names.sort_by(|a, b| {
        let ia = sections.iter().position(|s| s == a);
        let ib = sections.iter().position(|s| s == b);
        ia.cmp(&ib).then_with(|| a.cmp(b))
    });
    let mut out = Vec::with_capacity(tasks.len());
    for name in section_names {
        let mut open: Vec<Task> = tasks
            .iter()
            .filter(|t| t.section == name && t.is_open_in(open_states))
            .cloned()
            .collect();
        let mut closed: Vec<Task> = tasks
            .iter()
            .filter(|t| t.section == name && !t.is_open_in(open_states))
            .cloned()
            .collect();
        open.sort_by(|a, b| {
            b.defer
                .cmp(&a.defer)
                .then_with(|| crate::roadmap::id_key(&a.id).cmp(&crate::roadmap::id_key(&b.id)))
        });
        closed.sort_by_key(|t| crate::roadmap::id_key(&t.id));
        out.extend(open);
        out.extend(closed);
    }
    out
}

/// Next id for a new task: a direct child of `parent`, or the next
/// top-level number. `ids` covers every id ever issued.
pub fn next_task_id(ids: &[String], parent: Option<&str>) -> String {
    if let Some(parent) = parent {
        let prefix = format!("{parent}.");
        let mut n = 1u32;
        for id in ids {
            if let Some(rest) = id.strip_prefix(&prefix) {
                if let Ok(v) = rest.parse::<u32>() {
                    n = n.max(v + 1);
                }
            }
        }
        format!("{parent}.{n}")
    } else {
        let max = ids
            .iter()
            .filter_map(|i| i.split('.').next()?.parse::<u32>().ok())
            .max()
            .unwrap_or(0);
        format!("{:02}", max + 1)
    }
}

// ---------------------------------------------------------------------------
// Archive moves
// ---------------------------------------------------------------------------

/// Move a task directory tree, merging into an existing destination: an
/// archived subtree lands beside any earlier one (ids never collide, but a
/// parent archived after its children were means the destination exists).
pub fn move_tree(src: &Path, dst: &Path) -> Result<()> {
    if let Some(parent) = dst.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("cannot create {}", parent.display()))?;
    }
    if !dst.exists() {
        std::fs::rename(src, dst)
            .with_context(|| format!("cannot move {} to {}", src.display(), dst.display()))?;
        return Ok(());
    }
    for entry in std::fs::read_dir(src).with_context(|| format!("cannot read {}", src.display()))? {
        let entry = entry?;
        let from = entry.path();
        let to = dst.join(entry.file_name());
        if to.exists() {
            if from.is_dir() {
                move_tree(&from, &to)?;
                std::fs::remove_dir(&from).ok();
            } else {
                std::fs::remove_file(&to).ok();
                std::fs::rename(&from, &to)?;
            }
        } else {
            std::fs::rename(&from, &to)?;
        }
    }
    std::fs::remove_dir(src).with_context(|| format!("cannot remove {}", src.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn id_and_path_are_bidirectionally_derivable() {
        let cwd = Path::new("/proj");
        assert_eq!(
            file_for(cwd, "204.1.1"),
            Path::new("/proj/.w1mer/tasks/204/1/1/task.toml")
        );
        assert_eq!(
            file_for(cwd, "34"),
            Path::new("/proj/.w1mer/tasks/34/task.toml")
        );
        assert_eq!(id_from_rel("204/1/1/task.toml"), "204.1.1");
        assert_eq!(id_from_rel("34/task.toml"), "34");
    }

    #[test]
    fn toml_roundtrips_multiline_effect_and_body() {
        let task = Task {
            id: "204.1".into(),
            state: "todo".into(),
            section: "bug".into(),
            defer: 2,
            doc: "detail/1.md".into(),
            title: "首句结论".into(),
            effect: "第一句。\n第二句。".into(),
            body: "全文\n带换行\n与 | 竖线".into(),
            goal: "目标一句。目标两句。".into(),
            acceptance: vec!["验收一条 ≤40 字".into()],
        };
        let text = render(&task).unwrap();
        assert!(text.contains("id = "), "{text}");
        assert!(text.contains("defer = 2"), "{text}");
        assert!(
            text.contains("\"\"\""),
            "multi-line strings expected: {text}"
        );
        let back: Task = toml::from_str(&text).unwrap();
        assert_eq!(back.effect, task.effect);
        assert_eq!(back.body, task.body);
        assert_eq!(back.defer, 2);
        // goal/acceptance round-trip: the optional fields survive the
        // render/parse cycle unchanged.
        assert_eq!(back.goal, task.goal);
        assert_eq!(back.acceptance, task.acceptance);
        // A task file without the fields reads with empty defaults.
        let legacy: Task = toml::from_str("id = \"1\"\nstate = \"todo\"\n").unwrap();
        assert_eq!(legacy.goal, "");
        assert!(legacy.acceptance.is_empty());
        // Sentence counting drives the ≤3-sentence budget.
        assert_eq!(goal_sentences("甲。乙。丙。"), 3);
        assert_eq!(goal_sentences("甲。乙。丙。丁。"), 4);
        assert_eq!(goal_sentences(""), 0);
    }

    #[test]
    fn walk_finds_every_level_and_the_path_prefix_parent() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join(".w1mer/tasks");
        for id in ["204", "204.1", "204.1.1", "34"] {
            let path = file_under(&root, id);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(
                path,
                format!(
                    "id = \"{id}\"\nstate = \"todo\"\nsection = \"bug\"\ndefer = 0\ndoc = \"—\"\ntitle = \"t{id}\"\neffect = \"\"\nbody = \"\"\n"
                ),
            )
            .unwrap();
        }
        // A sidecar file and an evidence/ dir: untouched by the walk.
        std::fs::create_dir_all(root.join("204").join("evidence")).unwrap();
        std::fs::write(root.join("204").join("evidence").join("probe.txt"), "x").unwrap();

        let files = walk_files(&root).unwrap();
        let ids: Vec<&str> = files.iter().map(|f| f.id.as_str()).collect();
        assert_eq!(ids, vec!["34", "204", "204.1", "204.1.1"]);
        let by_id: Vec<(&str, Option<&str>)> = files
            .iter()
            .map(|f| (f.id.as_str(), f.parent.as_deref()))
            .collect();
        assert_eq!(
            by_id,
            vec![
                ("34", None),
                ("204", None),
                ("204.1", Some("204")),
                ("204.1.1", Some("204.1")),
            ]
        );

        let all = load_all(tmp.path()).unwrap();
        assert_eq!(all.len(), 4);
        assert_eq!(all[1].id, "204");
        // The sidecar survived: the CLI only reads task.toml.
        assert!(root.join("204/evidence/probe.txt").is_file());
    }

    #[test]
    fn ordered_puts_open_first_by_defer_then_closed() {
        let t = |id: &str, section: &str, state: &str, defer: i64| Task {
            id: id.into(),
            state: state.into(),
            section: section.into(),
            defer,
            doc: "—".into(),
            title: format!("t{id}"),
            effect: String::new(),
            body: String::new(),
            goal: String::new(),
            acceptance: Vec::new(),
        };
        let tasks = vec![
            t("02", "perf", "todo", 0),
            t("01", "perf", "todo", 3),
            t("03", "perf", "done", 0),
        ];
        let out = ordered(
            tasks,
            false,
            &[],
            &["todo".to_string(), "issue".to_string()],
            &["perf".to_string()],
        );
        let ids: Vec<&str> = out.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(ids, vec!["01", "02", "03"]);
    }

    #[test]
    fn move_tree_merges_into_an_existing_destination() {
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("src/204");
        let dst = tmp.path().join("dst/204");
        std::fs::create_dir_all(src.join("1")).unwrap();
        std::fs::write(src.join("task.toml"), "id = \"204\"\n").unwrap();
        std::fs::write(src.join("1").join("task.toml"), "id = \"204.1\"\n").unwrap();
        std::fs::create_dir_all(dst.join("2")).unwrap();
        std::fs::write(dst.join("2").join("task.toml"), "id = \"204.2\"\n").unwrap();

        move_tree(&src, &dst).unwrap();
        assert!(!src.exists());
        assert!(dst.join("task.toml").is_file());
        assert!(dst.join("1/task.toml").is_file());
        assert!(dst.join("2/task.toml").is_file());
    }

    #[test]
    fn next_task_id_children_and_top_level() {
        let ids: Vec<String> = ["05", "05.1", "05.2.1", "34"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(next_task_id(&ids, Some("05")), "05.2");
        assert_eq!(next_task_id(&ids, Some("05.2")), "05.2.2");
        assert_eq!(next_task_id(&ids, None), "35");
        assert_eq!(next_task_id(&[], None), "01");
    }
}
