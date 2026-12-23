//! `w1mer doctor`: read-only archive/install health check.
//!
//! Errors are structural (corrupt schema/STATE, duplicate or unparseable
//! task files); warnings are drift (legacy docs, stale agent copies, zombie
//! ledger entries).

use anyhow::Result;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::assets;
use crate::cmd::series::{doc_cell_status, review_doc_for, review_state_for, walk};
use crate::frontmatter;
use crate::schema::{PhaseEntry, Schema};
use crate::tasks;
use crate::util::PLANNING_DIR;
use crate::wstore;

struct Report {
    errors: Vec<String>,
    warns: Vec<String>,
    infos: Vec<String>,
}

impl Report {
    fn error(&mut self, msg: impl Into<String>) {
        self.errors.push(msg.into());
    }
    fn warn(&mut self, msg: impl Into<String>) {
        self.warns.push(msg.into());
    }
    fn info(&mut self, msg: impl Into<String>) {
        self.infos.push(msg.into());
    }
}

/// Repair both parent/child state contradictions until the task tree is
/// consistent again. Returns how many task files changed and records each
/// written path in `touched` for the path-scoped commit.
fn fix_parent_contradictions(
    cwd: &Path,
    zh: bool,
    open_states: &[String],
    touched: &mut Vec<PathBuf>,
) -> Result<usize> {
    let all = tasks::load_all(cwd)?;
    let max_passes = all.len().saturating_mul(2) + 4;
    let mut fixed = 0usize;
    // Each pass changes at least one task file and there are finitely many.
    for _ in 0..max_passes {
        let mut all = tasks::load_all(cwd)?;

        // A closed parent must not have an open descendant: reopen its chain.
        let reopen_from = all.iter().find_map(|parent| {
            if parent.is_open_in(open_states) {
                return None;
            }
            let prefix = format!("{}.", parent.id);
            all.iter()
                .find(|kid| kid.id.starts_with(&prefix) && kid.is_open_in(open_states))
                .map(|kid| kid.id.clone())
        });
        if let Some(kid) = reopen_from {
            let reopened =
                crate::cmd::roadmap_cmds::auto_reopen_ancestors(&mut all, &kid, zh, open_states);
            if reopened.is_empty() {
                break;
            }
            for id in &reopened {
                if let Some(t) = all.iter().find(|t| &t.id == id) {
                    tasks::save(cwd, t)?;
                    touched.push(tasks::file_for(cwd, &t.id));
                }
            }
            fixed += reopened.len();
            continue;
        }

        // An open parent whose descendants are all closed must be closed.
        let close_from = all.iter().find_map(|parent| {
            if !parent.is_open_in(open_states) {
                return None;
            }
            let prefix = format!("{}.", parent.id);
            let kids: Vec<&tasks::Task> = all
                .iter()
                .filter(|kid| kid.id.starts_with(&prefix))
                .collect();
            if !kids.is_empty() && kids.iter().all(|kid| !kid.is_open_in(open_states)) {
                kids.first().map(|kid| kid.id.clone())
            } else {
                None
            }
        });
        if let Some(kid) = close_from {
            let closed =
                crate::cmd::roadmap_cmds::auto_close_ancestors(&mut all, &kid, zh, open_states);
            if closed.is_empty() {
                break;
            }
            for (id, _) in &closed {
                if let Some(t) = all.iter().find(|t| &t.id == id) {
                    tasks::save(cwd, t)?;
                    touched.push(tasks::file_for(cwd, &t.id));
                }
            }
            fixed += closed.len();
            continue;
        }
        break;
    }
    Ok(fixed)
}

pub fn run(cwd: &Path, schema: &Schema, json: bool, verbose: bool, fix: bool) -> Result<i32> {
    if fix {
        // The repair itself must be one critical section: other agents may be
        // writing task files or indexes at the same time.
        let guard = crate::state::lock(cwd)?;
        let open_states = schema
            .types
            .get("task")
            .map(|t| t.open_states.as_slice())
            .unwrap_or(&[]);
        let mut touched: Vec<PathBuf> = Vec::new();
        let fixed = fix_parent_contradictions(cwd, schema.zh(), open_states, &mut touched)?;
        if fixed > 0 && !json {
            println!("doctor --fix: repaired {fixed} parent/child contradiction(s)");
        }
        // Zombie ledger entries: `batch end` only closes the current task and
        // agents may not hand-edit STATE.json, so without this there is no CLI
        // path back to a consistent ledger.
        let sp = state_path(cwd);
        if sp.exists() {
            let mut st = crate::state::load(cwd)?;
            let current = st.current.clone();
            let mut closed = 0usize;
            for (id, entry) in st.tasks.iter_mut() {
                if entry.end.is_some() || Some(id.as_str()) == current.as_deref() {
                    continue;
                }
                entry.end = entry
                    .base
                    .clone()
                    .or_else(|| crate::git::Git::new(cwd).head().ok())
                    .or_else(|| Some(String::new()));
                entry.ended = Some(crate::util::now_iso());
                entry.annotate_delivery();
                if entry.delivered_by.is_none() {
                    entry.delivered_by = Some("incomplete".into());
                }
                closed += 1;
            }
            if closed > 0 {
                crate::state::save_locked(cwd, &mut st)?;
                touched.push(state_path(cwd));
                if !json {
                    println!(
                        "doctor --fix: closed {closed} unclosed non-current STATE.json entr{}",
                        if closed == 1 { "y" } else { "ies" }
                    );
                }
            }
        }
        if json {
            crate::cmd::build::build_inner_quiet(cwd, schema)?;
        } else {
            crate::cmd::build::build_inner(cwd, schema)?;
        }
        touched.push(cwd.join(PLANNING_DIR).join(crate::cmd::build::GRAPH_NAME));
        drop(guard);
        // Only a repair leaves the archive dirty; a no-op `--fix` changes
        // nothing and the commit helper skips the empty staged set.
        wstore::commit_paths(cwd, "doctor: repair archive", &touched);
    }

    let report = scan(cwd, schema, verbose)?;
    if json {
        let payload = serde_json::json!({
            "errors": report.errors,
            "warnings": report.warns,
            "info": report.infos,
        });
        println!("{}", serde_json::to_string_pretty(&payload)?);
    } else {
        for i in &report.infos {
            println!("INFO  {i}");
        }
        for w in &report.warns {
            println!("WARN  {w}");
        }
        for e in &report.errors {
            println!("ERROR {e}");
        }
        println!(
            "doctor: {} error(s), {} warning(s)  (w1mer {})",
            report.errors.len(),
            report.warns.len(),
            env!("CARGO_PKG_VERSION")
        );
    }
    Ok(if report.errors.is_empty() { 0 } else { 1 })
}

/// The read-only checks behind `run`: structural errors and drift warnings.
/// `verbose` only changes the detail level of the warnings, never which
/// checks run. The series-directory checks follow the layout: with the
/// task tree present the series directories are retired into `tasks/`, so
/// an absent one is the post-relocation state, not drift.
fn scan(cwd: &Path, schema: &Schema, verbose: bool) -> Result<Report> {
    let mut report = Report {
        errors: Vec::new(),
        warns: Vec::new(),
        infos: Vec::new(),
    };
    let root = cwd.join(PLANNING_DIR);

    // 1. Per-type directories: unindexed / duplicate / unresolved ids.
    // Layout detection: with the task tree present the series directories
    // are retired into `tasks/` — an absent one is the post-relocation
    // state, not drift (the task-tree checks below take over). The old
    // layout keeps the missing-directory warning.
    let task_tree = root.join(tasks::TASKS_DIR).is_dir();
    for (name, tdef) in &schema.types {
        if name == "task" {
            if !task_tree {
                report.error("task: .w1mer/tasks/ missing (run 'w1mer roadmap migrate')");
            }
            continue;
        }
        let dir = root.join(&tdef.dir);
        if !dir.is_dir() {
            if task_tree {
                continue;
            }
            report.warn(format!(
                "{name}: directory {}/ missing (no entries yet)",
                tdef.dir
            ));
            continue;
        }
        // Read every candidate file, not the id map: the map silently collapses
        // duplicates, and duplicate ids are exactly what doctor must report.
        let mut files = Vec::new();
        walk(&dir, tdef.recursive, &mut files)?;
        files.sort();
        let mut ids: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let mut no_id: Vec<String> = Vec::new();
        for p in &files {
            let fname = p
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("")
                .to_string();
            let meta = frontmatter::read_meta(p)?;
            match frontmatter::get(&meta, "id") {
                Some(id) => {
                    if id.contains('{') {
                        report.warn(format!(
                            "{name}: unresolved id template {id:?} in {fname} \
                             (adopt it: w1mer adopt {name} {})",
                            p.strip_prefix(cwd).unwrap_or(p).display()
                        ));
                    }
                    ids.entry(id.to_string()).or_default().push(fname);
                }
                None => no_id.push(fname),
            }
        }
        for (id, names) in &ids {
            if names.len() > 1 {
                report.warn(format!(
                    "{name}: duplicate id {id} ({}); only one can be indexed",
                    names.join(" vs ")
                ));
            }
        }
        if !no_id.is_empty() {
            let shown: Vec<String> = no_id.iter().take(3).cloned().collect();
            let more = if no_id.len() > 3 {
                format!(", ... (+{})", no_id.len() - 3)
            } else {
                String::new()
            };
            report.warn(format!(
                "{name}: {} file(s) without frontmatter id are not indexed: {}{}",
                no_id.len(),
                shown.join(", "),
                more
            ));
        }
        // Subdirectories with unindexed docs (legacy `explore/` trees).
        let mut subdirs: Vec<_> = std::fs::read_dir(&dir)?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.is_dir())
            .collect();
        subdirs.sort();
        for sd in subdirs {
            let n = walk_count(&sd);
            if n > 0 && !tdef.recursive {
                let rel = sd.strip_prefix(cwd).unwrap_or(&sd).display().to_string();
                report.warn(format!(
                    "{name}: {rel} holds {n} unindexed file(s); run \
                     'w1mer adopt {name} {rel} --all --dry-run' (referenced files need \
                     --include-referenced, or add ids and set `recursive: true`)"
                ));
            }
        }
    }

    // 2. tasks/ structural checks.
    let tdir = root.join(tasks::TASKS_DIR);
    if tdir.is_dir() {
        let files = tasks::walk_files(&tdir)?;
        let task = schema.types.get("task");
        let open_states = task.map(|t| t.open_states.as_slice()).unwrap_or(&[]);
        let legal_status = |state: &str| match task {
            Some(t) if !t.states.is_empty() => t.states.iter().any(|s| s == state),
            _ => matches!(state, "todo" | "done" | "reviewed" | "issue"),
        };
        let mut rows: Vec<tasks::Task> = Vec::new();
        let mut counts: BTreeMap<String, usize> = BTreeMap::new();
        for f in &files {
            let raw = match std::fs::read_to_string(&f.path) {
                Ok(text) => text,
                Err(e) => {
                    report.error(format!("{}: {e}", f.path.display()));
                    continue;
                }
            };
            let mut t: tasks::Task = match toml::from_str(&raw) {
                Ok(t) => t,
                Err(e) => {
                    report.error(format!("{}: {e}", f.path.display()));
                    continue;
                }
            };
            if !t.id.is_empty() && t.id != f.id {
                report.warn(format!(
                    "{}: id {:?} does not match its path ({})",
                    f.path.display(),
                    t.id,
                    f.id
                ));
            }
            t.id = f.id.clone();
            *counts.entry(t.id.clone()).or_default() += 1;
            if !legal_status(&t.state) {
                report.error(format!("{} has illegal state {:?}", t.id, t.state));
            }
            rows.push(t);
        }
        for (id, n) in counts.iter().filter(|(_, n)| **n > 1) {
            report.error(format!("duplicate task id {id} appears {n} times"));
        }
        // Parent/child contradictions.
        let by_id: BTreeMap<&str, &tasks::Task> = rows.iter().map(|t| (t.id.as_str(), t)).collect();
        let mut parents_all_closed = Vec::new();
        for row in &rows {
            if !row.is_open_in(open_states) {
                continue;
            }
            let prefix = format!("{}.", row.id);
            let kids: Vec<&&tasks::Task> = by_id
                .iter()
                .filter(|(id, _)| id.starts_with(&prefix))
                .map(|(_, r)| r)
                .collect();
            if !kids.is_empty() && kids.iter().all(|k| !k.is_open_in(open_states)) {
                parents_all_closed.push(row.id.clone());
            }
        }
        // The other direction: a closed parent must not have open descendants.
        let mut closed_with_open_kids = Vec::new();
        for row in &rows {
            if row.is_open_in(open_states) {
                continue;
            }
            let prefix = format!("{}.", row.id);
            if by_id
                .iter()
                .any(|(id, kid)| id.starts_with(&prefix) && kid.is_open_in(open_states))
            {
                closed_with_open_kids.push(row.id.clone());
            }
        }
        let open_ids: Vec<&str> = rows
            .iter()
            .filter(|t| t.is_open_in(open_states))
            .map(|t| t.id.as_str())
            .collect();
        let mut missing_docs = Vec::new();
        let mut label_docs = Vec::new();
        let mut no_card = Vec::new();
        let mut epic_missing = Vec::new();
        let mut epic_label = Vec::new();
        let mut epic_no_card = Vec::new();
        for row in &rows {
            if row.is_open_in(open_states) {
                let prefix = format!("{}.", row.id);
                let leaf = !open_ids.iter().any(|id| id.starts_with(&prefix));
                let (kind, d) = doc_cell_status(cwd, schema, &row.doc);
                match (kind, leaf) {
                    ("missing", true) => missing_docs.push((row.id.clone(), d)),
                    ("label", true) => label_docs.push((row.id.clone(), d)),
                    ("none", true) => no_card.push(row.id.clone()),
                    ("missing", false) => epic_missing.push((row.id.clone(), d)),
                    ("label", false) => epic_label.push((row.id.clone(), d)),
                    ("none", false) => epic_no_card.push(row.id.clone()),
                    _ => {}
                }
            }
        }
        let open = rows.iter().filter(|t| t.is_open_in(open_states)).count();
        report.info(format!(
            "tasks: {} tasks, {open} open, {} closed",
            rows.len(),
            rows.len() - open
        ));

        // Review doc state must agree with the task it belongs to.
        let mut review_mismatches = Vec::new();
        for row in &rows {
            let (rel, exists) = review_doc_for(cwd, schema, &row.id);
            let path = root.join(&rel);
            let Some(state) = review_state_for(&path, &rel) else {
                if row.state == "reviewed" {
                    if exists && rel.starts_with("tasks/") {
                        review_mismatches.push(format!(
                            "{}: reviewed but {rel} has no ## 判定 verdict (unfinished)",
                            row.id
                        ));
                    } else {
                        review_mismatches
                            .push(format!("{}: reviewed but {rel} is missing", row.id));
                    }
                }
                continue;
            };
            let mismatch = match (row.state.as_str(), state.as_str()) {
                ("reviewed", s) if s != "ok" => Some(format!("reviewed but review state is {s}")),
                ("issue", s) if s != "issues" => Some(format!("issue but review state is {s}")),
                (s, "issues") if s != "issue" => {
                    Some(format!("review state is issues but task is {s}"))
                }
                ("issue", "ok") => Some("review is ok but task is issue".to_string()),
                _ => None,
            };
            if let Some(msg) = mismatch {
                review_mismatches.push(format!("{}: {msg}", row.id));
            }
        }
        if !review_mismatches.is_empty() {
            if verbose {
                for m in &review_mismatches {
                    report.warn(format!("review/task mismatch — {m}"));
                }
            } else {
                report.warn(format!(
                    "{} task/review state mismatch(es) (--verbose lists them)",
                    review_mismatches.len()
                ));
            }
        }
        if verbose {
            for id in &parents_all_closed {
                report.warn(format!(
                    "parent {id} is open but all descendants are closed"
                ));
            }
            for id in &closed_with_open_kids {
                report.warn(format!("parent {id} is closed but has open descendants"));
            }
            for (id, d) in &missing_docs {
                report.warn(format!("{id} doc points at a missing file {d}"));
            }
            for (id, d) in &label_docs {
                report.warn(format!("{id} doc is a label, not a path: {d:?}"));
            }
            for id in &no_card {
                report.warn(format!("{id} has no detail card (doc is empty)"));
            }
        } else {
            if !parents_all_closed.is_empty() {
                report.warn(format!(
                    "{} parent task(s) are open while all descendants are closed (--verbose lists them)",
                    parents_all_closed.len()
                ));
            }
            if !closed_with_open_kids.is_empty() {
                report.warn(format!(
                    "{} parent task(s) are closed while descendants are open (--verbose lists them)",
                    closed_with_open_kids.len()
                ));
            }
            if !missing_docs.is_empty() || !label_docs.is_empty() || !no_card.is_empty() {
                report.warn(format!(
                    "{} open leaf task(s) have no usable detail card ({} missing path, {} label, {} empty); \
                     this is the readiness backlog (--verbose lists them)",
                    missing_docs.len() + label_docs.len() + no_card.len(),
                    missing_docs.len(),
                    label_docs.len(),
                    no_card.len()
                ));
            }
        }
        let epic_bad = epic_missing.len() + epic_label.len() + epic_no_card.len();
        if epic_bad > 0 {
            report.info(format!(
                "{epic_bad} non-leaf open task(s) have no usable detail card \
                 ({} missing path, {} label, {} empty); readiness backlog, not schedulable",
                epic_missing.len(),
                epic_label.len(),
                epic_no_card.len()
            ));
        }
    }

    // 2b. Doc graph orphans: count only; `w1mer orphans` lists them and
    // `w1mer orphans --archive` packs them.
    let orphans = crate::cmd::orphans::orphans_on_disk(cwd, schema);
    if !orphans.is_empty() {
        report.warn(format!(
            "graph: {} orphan doc(s) have no edge to an open task; \
             `w1mer orphans` lists them, `w1mer orphans --archive` packs them",
            orphans.len()
        ));
    }

    // 2c. Lint: task-side template violations and legacy docs, aggregated
    // as one warning; `w1mer lint` lists them.
    let lint = crate::cmd::lint::scan(cwd, schema);
    if !lint.violations.is_empty() || !lint.legacy.is_empty() {
        report.warn(format!(
            "lint: {} template violation(s) and {} legacy doc(s) in tasks/ \
             (`w1mer lint` lists them)",
            lint.violations.len(),
            lint.legacy.len()
        ));
    }

    // 3. STATE ledger.
    let sp = state_path(cwd);
    if sp.exists() {
        match crate::state::load(cwd) {
            Err(e) => report.error(format!("STATE.json unreadable: {e}")),
            Ok(st) => {
                if let Some(cur) = &st.current {
                    match st.tasks.get(cur) {
                        None => report.error(format!("STATE.json: current={cur} has no record")),
                        Some(entry) => {
                            if entry.end.is_none() && !entry.not_done_roles().is_empty() {
                                report.warn(format!(
                                    "current batch {cur} has roles not done: {}",
                                    entry.not_done_roles().join(", ")
                                ));
                            }
                            if entry.delivered_by.as_deref() == Some("incomplete") {
                                report.warn(format!(
                                    "task {cur} was closed incomplete: {}",
                                    entry.missing_roles.clone().unwrap_or_default().join(", ")
                                ));
                            }
                        }
                    }
                }
                let zombies: Vec<String> = st
                    .tasks
                    .iter()
                    .filter(|(id, e)| e.end.is_none() && Some(id.as_str()) != st.current.as_deref())
                    .map(|(id, _)| id.clone())
                    .collect();
                if !zombies.is_empty() {
                    report.warn(format!(
                        "STATE.json has {} unclosed non-current entr{}: {}",
                        zombies.len(),
                        if zombies.len() == 1 { "y" } else { "ies" },
                        zombies.join(", ")
                    ));
                }
                // Zombie roles: closed batches whose roles never finished.
                // Open batches are the current-batch check's business — a
                // WORKING role mid-batch is normal, not a zombie.
                let zombie_roles: Vec<String> = st
                    .tasks
                    .iter()
                    .filter(|(_, e)| e.end.is_some())
                    .flat_map(|(id, e)| {
                        e.roles
                            .iter()
                            .filter(|(_, i)| i.joined && !i.done)
                            .map(move |(r, _)| format!("{id}:{r}"))
                    })
                    .collect();
                if !zombie_roles.is_empty() {
                    report.warn(format!(
                        "zombie roles (joined, never done): {}",
                        zombie_roles.join(", ")
                    ));
                }
                if verbose && st.tasks.len() > 200 {
                    report.warn(format!(
                        "STATE.json holds {} task records; consider `w1mer archive`",
                        st.tasks.len()
                    ));
                }
            }
        }
    }

    // 3b. The skill and the binary are distributed separately: refuse to
    // pretend a stale binary is fine.
    if let Some(min) = &schema.min_cli {
        let current = env!("CARGO_PKG_VERSION");
        if !crate::util::version_ge(current, min) {
            report.error(format!(
                "w1mer {current} is older than this archive's min_cli {min}; upgrade the binary"
            ));
        }
    }

    // 3d. Staleness backstop: anchor-dead docs nobody has touched in more
    // than the configured number of batches. Count only; `w1mer staleness
    // --report` lists them, `--verbose` names the docs.
    let stale = crate::cmd::staleness::unprocessed_anchor_dead(cwd, schema);
    if !stale.is_empty() {
        if verbose {
            for (rel, batches) in &stale {
                report.warn(format!(
                    "staleness: {PLANNING_DIR}/{rel} anchor-dead for {batches} batches"
                ));
            }
        }
        report.warn(format!(
            "{} anchor-dead doc(s) older than {} batches; \
             `w1mer staleness --report` lists them",
            stale.len(),
            schema.staleness.batches
        ));
    }

    // 3c. The agents invoke `w1mer` from PATH; a stale launcher shadowing the
    // binary is a classic migration failure.
    let exe = std::env::current_exe().ok();
    match which("w1mer") {
        None => report.warn(
            "w1mer is not on PATH; add ~/.local/bin to PATH or run `w1mer install` so agents can find the CLI",
        ),
        Some(found) => {
            let same = match (&exe, found.canonicalize()) {
                (Some(a), Ok(b)) => a.canonicalize().map(|a| a == b).unwrap_or(false),
                _ => false,
            };
            if !same {
                report.warn(format!(
                    "`w1mer` on PATH resolves to {} (not this binary: {}); \
                     re-run `w1mer install` or fix PATH order",
                    found.display(),
                    exe.map(|p| p.display().to_string())
                        .unwrap_or_else(|| "-".into())
                ));
            }
        }
    }

    // 4. Dual-schema drift: a root `w1mer.yaml` next to `.w1mer/schema.yaml`.
    if cwd.join("w1mer.yaml").exists() {
        report.warn(
            "root w1mer.yaml exists alongside .w1mer/schema.yaml; the CLI only reads the latter",
        );
    }

    // 5. Installed host agents vs the copies embedded in this binary.
    let mut drift: BTreeMap<String, (usize, usize)> = BTreeMap::new();
    for (host, rel, bytes) in assets::HOST_AGENTS {
        let Some(dest) = host_dir(host) else { continue };
        if !dest.is_dir() {
            continue;
        }
        let installed = dest.join(rel);
        let entry = drift.entry(host.to_string()).or_default();
        if !installed.exists() {
            entry.0 += 1;
            if verbose {
                report.warn(format!(
                    "{host}: agent {rel} not installed in {}",
                    dest.display()
                ));
            }
        } else if std::fs::read(&installed)
            .map(|b| b != *bytes)
            .unwrap_or(true)
        {
            entry.1 += 1;
            if verbose {
                report.warn(format!(
                    "{host}: agent {rel} differs from the embedded copy (re-run 'w1mer install --host {host}')"
                ));
            }
        }
    }
    for (host, (missing, differs)) in drift {
        if missing + differs > 0 {
            report.warn(format!(
                "{host}: {missing} agent file(s) missing, {differs} differ from the embedded copy \
                 (re-run 'w1mer install --host {host}')"
            ));
        }
    }

    // 6. Orientation maps are a fast path, not a second overview doc: having
    // both means agents silently pick one and the other drifts.
    let maps = ["ARCH_MAP.md", "ORIENT.md"]
        .iter()
        .filter(|name| root.join("codebase").join(name).is_file())
        .count();
    if maps > 1 {
        report.warn(
            "both codebase/ARCH_MAP.md and codebase/ORIENT.md exist; agents read only the first one",
        );
    }

    // 7. CHANGES.md backlog: too many un-compacted lines means sync never ran.
    let changes = crate::cmd::codebase::changes_path(&root);
    if let Ok(text) = std::fs::read_to_string(&changes) {
        let deltas = crate::cmd::codebase::parse_deltas(&text);
        let lines = text.lines().count();
        if deltas.len() > 50 {
            report.warn(format!(
                "CHANGES.md has {} un-compacted delta(s); run `w1mer sync --apply`",
                deltas.len()
            ));
        } else if lines > 300 {
            report.warn(format!(
                "CHANGES.md is {lines} lines but holds only {} delta bullet(s); \
                 only `## Deltas` bullets are compacted, so prose there is dead weight \
                 (move it to a task-side document)",
                deltas.len()
            ));
        }
    }

    // 8. Artifact registry: parse validation. The registry is auxiliary, so
    // nothing here blocks: broken YAML and unknown keys are warnings, and
    // `batch start` skips the copy instead of failing.
    let reg = root.join(crate::cmd::artifact::REGISTRY_NAME);
    if reg.is_file() {
        match std::fs::read_to_string(&reg) {
            Err(e) => report.warn(format!(
                "artifact_registry.yaml unreadable: {e}; batch start will skip the copy"
            )),
            Ok(text) => match crate::cmd::artifact::parse_registry(&text) {
                Err(e) => report.warn(format!(
                    "artifact_registry.yaml: {e}; batch start will skip the copy"
                )),
                Ok(parsed) => {
                    for w in &parsed.warnings {
                        report.warn(format!("artifact_registry.yaml: {w}"));
                    }
                    if verbose {
                        report.info(format!("artifact registry: {} rule(s)", parsed.rules.len()));
                    }
                }
            },
        }
    }

    // 9. Batch hooks: informational listing of the configured boundary
    // commands. A project without hooks says nothing.
    let hook_cmds = |phase: &str| -> Option<Vec<String>> {
        schema.hooks.get(phase).map(|e| match e {
            PhaseEntry::List(v) => v.clone(),
            // Map order sorts `_` before the named roles.
            PhaseEntry::ByRole(m) => m.values().flatten().cloned().collect(),
        })
    };
    let mut parts = Vec::new();
    if let Some(cmds) = hook_cmds("batch_start").filter(|c| !c.is_empty()) {
        parts.push(format!("batch_start: {}", cmds.join("; ")));
    }
    if let Some(cmds) = hook_cmds("batch_end").filter(|c| !c.is_empty()) {
        parts.push(format!("batch_end: {}", cmds.join("; ")));
    }
    if !parts.is_empty() {
        report.info(format!("batch hooks ({})", parts.join(", ")));
    }

    // 10. Phase tables: an unknown phase key or role key never runs, so it
    // is a typo worth surfacing.
    const KNOWN_ROLES: [&str; 5] = ["reviewer", "implementer", "explorer", "fixer", "mapper"];
    for (name, table) in [("gates", &schema.gates), ("hooks", &schema.hooks)] {
        for (phase, entry) in table {
            if !crate::schema::PHASES.contains(&phase.as_str()) {
                report.warn(format!(
                    "{name}: unknown phase '{phase}' (use {})",
                    crate::schema::PHASES.join(", ")
                ));
            }
            if let PhaseEntry::ByRole(map) = entry {
                for role in map.keys() {
                    if role != "_" && !KNOWN_ROLES.contains(&role.as_str()) {
                        report.warn(format!(
                            "{name}.{phase}: unknown role '{role}' (known: {})",
                            KNOWN_ROLES.join(", ")
                        ));
                    }
                }
            }
        }
    }

    Ok(report)
}

fn which(name: &str) -> Option<std::path::PathBuf> {
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        let cand = dir.join(if cfg!(windows) {
            format!("{name}.exe")
        } else {
            name.to_string()
        });
        if cand.is_file() {
            return Some(cand);
        }
    }
    None
}

fn state_path(cwd: &Path) -> std::path::PathBuf {
    cwd.join(PLANNING_DIR).join(crate::state::STATE_NAME)
}

fn walk_count(dir: &Path) -> usize {
    let mut n = 0;
    if let Ok(entries) = std::fs::read_dir(dir) {
        for e in entries.flatten() {
            let p = e.path();
            if p.is_dir() {
                n += walk_count(&p);
            } else if p.extension().and_then(|x| x.to_str()) == Some("md") {
                n += 1;
            }
        }
    }
    n
}

pub fn host_dir(host: &str) -> Option<std::path::PathBuf> {
    let home = crate::util::home_dir()?;
    Some(match host {
        "opencode" => home.join(".config/opencode/agents"),
        "claude-code" => home.join(".claude/agents"),
        "codex" => home.join(".codex/agents"),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scaffold() -> tempfile::TempDir {
        let tmp = tempfile::tempdir().unwrap();
        crate::cmd::init::run(tmp.path()).unwrap();
        tmp
    }

    /// The task-tree layout: `tasks/` exists, so the retired series
    /// directories are absent by design and must not warn.
    #[test]
    fn task_tree_layout_silences_retired_series_dirs() {
        let tmp = scaffold();
        let cwd = tmp.path();
        assert!(cwd.join(PLANNING_DIR).join(tasks::TASKS_DIR).is_dir());
        // No series directory exists in a fresh scaffold; the task tree does.
        let report = scan(cwd, &Schema::load(cwd).unwrap(), false).unwrap();
        let missing: Vec<&String> = report
            .warns
            .iter()
            .filter(|w| w.contains("missing (no entries yet)"))
            .collect();
        assert!(missing.is_empty(), "{missing:?}");
    }

    /// The old layout: no `tasks/` tree, so a missing series directory is
    /// real drift and keeps its warning.
    #[test]
    fn old_layout_keeps_missing_series_dir_warnings() {
        let tmp = scaffold();
        let cwd = tmp.path();
        std::fs::remove_dir_all(cwd.join(PLANNING_DIR).join(tasks::TASKS_DIR)).unwrap();
        let report = scan(cwd, &Schema::load(cwd).unwrap(), false).unwrap();
        // The task tree itself is now an error, and the absent series dirs
        // warn as before.
        assert!(
            report.errors.iter().any(|e| e.contains("tasks/ missing")),
            "{:?}",
            report.errors
        );
        assert!(
            report
                .warns
                .iter()
                .any(|w| w.contains("detail: directory detail/ missing")),
            "{:?}",
            report.warns
        );
    }

    /// Zombie roles: a closed batch whose role never finished warns; the open
    /// current batch is the current-batch check's business, a done role and a
    /// never-joined role stay quiet.
    #[test]
    fn doctor_warns_on_zombie_roles() {
        let tmp = scaffold();
        let cwd = tmp.path();
        let state = serde_json::json!({
            "version": 1,
            "current": "01",
            "tasks": {
                "01": {
                    "type": "main",
                    "base": "aaa",
                    "roles": {
                        "reviewer": {"joined": true, "at": "x"},
                        "implementer": {"joined": true, "at": "y", "done": true, "done_at": "z"},
                        "explorer": {}
                    }
                },
                "02": {
                    "type": "sub",
                    "base": "aaa",
                    "end": "bbb",
                    "roles": {"fixer": {"joined": true, "at": "w"}}
                }
            }
        });
        std::fs::write(
            cwd.join(PLANNING_DIR).join("STATE.json"),
            serde_json::to_string_pretty(&state).unwrap(),
        )
        .unwrap();
        let report = scan(cwd, &Schema::load(cwd).unwrap(), false).unwrap();
        assert!(
            report
                .warns
                .iter()
                .any(|w| w.contains("current batch 01 has roles not done: reviewer, explorer")),
            "{:?}",
            report.warns
        );
        assert!(
            report
                .warns
                .iter()
                .any(|w| w.contains("zombie roles (joined, never done): 02:fixer")),
            "{:?}",
            report.warns
        );
    }

    /// Unknown phase/role keys in the gates/hooks tables never run, so they
    /// are typos doctor must warn about.
    #[test]
    fn doctor_warns_on_unknown_phase_and_role_keys() {
        let tmp = scaffold();
        let cwd = tmp.path();
        let schema_path = cwd.join(PLANNING_DIR).join("schema.yaml");
        let mut text = std::fs::read_to_string(&schema_path).unwrap();
        text.push_str(
            "\ngates:\n  batch_starts: [\"true\"]\n  role_done:\n    implmenter: [\"true\"]\nhooks:\n  role_done:\n    mapper: [\"true\"]\n",
        );
        std::fs::write(&schema_path, text).unwrap();
        let report = scan(cwd, &Schema::load(cwd).unwrap(), false).unwrap();
        assert!(
            report
                .warns
                .iter()
                .any(|w| w.contains("gates: unknown phase 'batch_starts'")),
            "{:?}",
            report.warns
        );
        assert!(
            report
                .warns
                .iter()
                .any(|w| w.contains("gates.role_done: unknown role 'implmenter'")),
            "{:?}",
            report.warns
        );
        // Known phases and roles (including `_`) stay silent.
        assert!(
            !report.warns.iter().any(|w| w.contains("hooks.role_done")),
            "{:?}",
            report.warns
        );
    }
}
