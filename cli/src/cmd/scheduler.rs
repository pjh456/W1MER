//! The `next` scheduler: who reviews, who implements, who explores.
//!
//! Everything here is derived from the archive and the ledger plus a few git
//! probes; keeping it separate from the lifecycle commands makes the decision
//! table testable on its own.

use anyhow::{bail, Result};
use std::path::Path;

use crate::cmd::batch_cmds::dirty_blocker;
use crate::cmd::roadmap_cmds::{self, task_status};
use crate::git::Git;
use crate::schema::Schema;
use crate::state;
use crate::util::PLANNING_DIR;

fn review_doc(cwd: &Path, task: &str) -> (String, bool) {
    let rel = format!("review/R_{}.md", task.replace('.', "_"));
    let exists = cwd.join(PLANNING_DIR).join(&rel).exists();
    (rel, exists)
}

/// The ROADMAP row a finished batch should be re-reviewed under.
///
/// A repair batch gets its own ledger id (`01.1`, `05.1.1`, ...) and has no row
/// of its own, so the review lands on the nearest ancestor that does. A main
/// batch normally resolves to itself; if its row vanished (archived/renamed)
/// the same ancestor walk keeps the review instead of silently dropping it.
fn resolve_review_target(cwd: &Path, batch_id: &str, kind: state::BatchType) -> Option<String> {
    if task_status(cwd, batch_id).is_some() {
        return Some(batch_id.to_string());
    }
    // A top-level main batch has no ancestor row to fall back to.
    if kind == state::BatchType::Main && !batch_id.contains('.') {
        return None;
    }
    let mut id = batch_id;
    while let Some((parent, _)) = id.rsplit_once('.') {
        id = parent;
        if task_status(cwd, id).is_some() {
            return Some(id.to_string());
        }
    }
    None
}

/// A repair batch gets its own ledger id (`01.1`, `01.2`, ...); reusing the
/// closed main-batch id would make `role-join` reject the fixer as a late join.
fn next_sub_batch_id(cwd: &Path, target: &str) -> Result<String> {
    let mut ids_text = std::fs::read_to_string(roadmap_cmds::roadmap_path(cwd)).unwrap_or_default();
    ids_text.push('\n');
    ids_text.push_str(&crate::cmd::archive_cmd::archived_ids_text(cwd));
    let row_ids = crate::roadmap::task_ids(&ids_text);
    for n in 1..=10_000u32 {
        let id = format!("{target}.{n}");
        if row_ids.contains(&id) {
            continue;
        }
        if state::find_entry(cwd, &id)?.is_none() {
            return Ok(id);
        }
    }
    bail!("cannot allocate a repair sub-batch id under {target}")
}

/// Scheduler for the orchestrator: who reviews, who implements, who explores.
/// Removes the arithmetic that a small orchestrator model gets wrong after a
/// context compaction.
pub fn run_next(cwd: &Path, schema: &Schema, json: bool) -> Result<()> {
    let st = state::load(cwd)?;
    let mut notes = Vec::new();

    // An open batch must be resumed before anything new is scheduled.
    if let Some(cur) = st.current.clone() {
        if let Some(entry) = st.tasks.get(&cur) {
            if entry.end.is_none() {
                let payload = serde_json::json!({
                    "mode": "resume",
                    "current": cur,
                    "batch_type": entry.kind.as_str(),
                    "base": entry.base,
                    "missing_roles": entry.missing_roles(),
                    "notes": notes,
                });
                if json {
                    println!("{}", serde_json::to_string_pretty(&payload)?);
                } else {
                    println!("mode: resume");
                    println!("current: {cur}  type={}", entry.kind.as_str());
                    println!(
                        "missing roles: {}",
                        if entry.missing_roles().is_empty() {
                            "-".to_string()
                        } else {
                            entry.missing_roles().join(", ")
                        }
                    );
                    println!("Finish or recover this batch before starting a new one.");
                }
                return Ok(());
            }
        }
    }

    // Most recently ended batch = the one the reviewer looks at in main mode.
    let prev = st
        .tasks
        .iter()
        .filter(|(_, e)| e.end.is_some())
        .max_by(|a, b| a.1.ended.cmp(&b.1.ended))
        .map(|(id, e)| (id.clone(), e.kind));

    // An issue leaf is the repair target, regardless of which task ended last:
    // in the three-way pipeline the reviewer of batch N flags task N-1 while
    // the implementer finishes N, so `prev` is often a clean task.
    let leaves = roadmap_cmds::open_leaves(cwd, schema)?;
    let issue = leaves.iter().find(|r| r.status() == "issue").cloned();
    let normal: Vec<crate::roadmap::TaskRow> = leaves
        .into_iter()
        .filter(|r| r.status() != "issue")
        .collect();
    let pick = normal.first().cloned();
    let next_pick = normal.get(1).cloned();
    let sub_batch = match &issue {
        Some(row) => Some(next_sub_batch_id(cwd, &row.id)?),
        None => None,
    };

    let mode = if issue.is_some() {
        "sub"
    } else if pick.is_some() || prev.is_some() {
        "main"
    } else {
        "idle"
    };
    if let Some(batch) = &sub_batch {
        notes.push(format!(
            "start the repair with `w1mer batch-start {batch} --type sub`"
        ));
    }

    // Dirty tree is the number one cause of a batch that silently starts from
    // the wrong base commit.
    match dirty_blocker(&Git::new(cwd)) {
        Ok(Some(files)) => notes.push(format!(
            "working tree has {} uncommitted path(s); batch-start will refuse without --allow-dirty",
            files.len()
        )),
        Ok(None) => {}
        Err(_) => notes.push("not a git repository: batch commands need `git init` first".into()),
    }
    let issues: Vec<String> = {
        let text = std::fs::read_to_string(roadmap_cmds::roadmap_path(cwd)).unwrap_or_default();
        crate::roadmap::all_rows(&text)
            .into_iter()
            .filter(|r| r.status() == "issue")
            .map(|r| r.id)
            .collect()
    };
    let epics = roadmap_cmds::open_epics(cwd, schema)?;
    if !epics.is_empty() {
        notes.push(format!(
            "{} open epic row(s) with open children were skipped by the scheduler: {}",
            epics.len(),
            epics.join(", ")
        ));
    }
    if !issues.is_empty() {
        notes.push(format!(
            "{} task(s) in `issue` state: {}",
            issues.len(),
            issues.join(", ")
        ));
    }
    let zombies: Vec<String> = st
        .tasks
        .iter()
        .filter(|(id, e)| e.end.is_none() && Some(id.as_str()) != st.current.as_deref())
        .map(|(id, _)| id.clone())
        .collect();
    if !zombies.is_empty() {
        notes.push(format!(
            "STATE.json has unclosed non-current entries: {}",
            zombies.join(", ")
        ));
    }

    let reviewer = if mode == "main" {
        prev.as_ref().and_then(|(batch_id, kind)| {
            let target_id = resolve_review_target(cwd, batch_id, *kind)?;
            if task_status(cwd, &target_id).as_deref() != Some("done") {
                return None;
            }
            let (doc, exists) = review_doc(cwd, &target_id);
            let mut value = serde_json::json!({
                "task": target_id,
                "status": "done",
                "review_doc": doc,
                "exists": exists,
            });
            if batch_id != &target_id {
                value["batch"] = serde_json::json!(batch_id);
            }
            Some(value)
        })
    } else {
        None
    };

    let slot = |row: Option<&crate::roadmap::TaskRow>| -> serde_json::Value {
        match row {
            Some(r) => {
                let doc = r.doc().to_string();
                let plan = doc != "—"
                    && !doc.is_empty()
                    && (cwd.join(PLANNING_DIR).join(&doc).exists()
                        || cwd.join(PLANNING_DIR).join("detail").join(&doc).exists()
                        || cwd
                            .join(PLANNING_DIR)
                            .join("detail")
                            .join("explore")
                            .join(&doc)
                            .exists());
                serde_json::json!({
                    "task": r.id,
                    "section": r.section,
                    "status": r.status(),
                    "defer": r.defer(),
                    "doc": doc,
                    "plan_exists": plan,
                })
            }
            None => serde_json::Value::Null,
        }
    };

    let fixer = issue.as_ref().map(|r| {
        let (doc, exists) = review_doc(cwd, &r.id);
        let mut value = slot(Some(r));
        value["review_doc"] = serde_json::json!(doc);
        value["review_exists"] = serde_json::json!(exists);
        value
    });

    let payload = serde_json::json!({
        "mode": mode,
        "batch_type": if mode == "sub" { "sub" } else { "main" },
        "target": if mode == "sub" {
            issue.as_ref().map(|r| r.id.clone())
        } else {
            pick.as_ref().map(|r| r.id.clone())
        },
        "batch": sub_batch,
        "reviewer": reviewer,
        "implementer": if mode == "sub" {
            serde_json::Value::Null
        } else {
            slot(pick.as_ref())
        },
        "fixer": fixer,
        "explorer": if mode == "sub" {
            serde_json::Value::Null
        } else {
            slot(next_pick.as_ref())
        },
        "notes": notes,
    });

    if json {
        println!("{}", serde_json::to_string_pretty(&payload)?);
        return Ok(());
    }

    println!("mode: {mode}");
    if mode == "sub" {
        if let Some(row) = &issue {
            let (doc, _) = review_doc(cwd, &row.id);
            println!(
                "target:      {}  [{}]  (repair the issues review)",
                row.id, row.section
            );
            if let Some(batch) = &sub_batch {
                println!("batch:       {batch}  (pass to batch-start --type sub)");
            }
            println!("fixer:       {}  review_doc={doc}", row.id);
        } else {
            println!("fixer:       -");
        }
        println!("reviewer:    -");
        println!("implementer: -");
        println!("explorer:    -");
    } else {
        if let Some(rev) = &reviewer {
            let s = |k: &str| rev[k].as_str().unwrap_or("-").to_string();
            match rev["batch"].as_str() {
                Some(batch) => println!(
                    "reviewer:    {}  (status={}, batch={}, review_doc={})",
                    s("task"),
                    s("status"),
                    batch,
                    s("review_doc")
                ),
                None => println!(
                    "reviewer:    {}  (status={}, review_doc={})",
                    s("task"),
                    s("status"),
                    s("review_doc")
                ),
            }
        } else {
            println!("reviewer:    -");
        }
        match &pick {
            Some(r) => println!(
                "implementer: {}  [{}, defer={}]  doc={}",
                r.id,
                r.section,
                r.defer(),
                r.doc()
            ),
            None => println!("implementer: -"),
        }
        match &next_pick {
            Some(r) => println!(
                "explorer:    {}  [{}, defer={}]  doc={}",
                r.id,
                r.section,
                r.defer(),
                r.doc()
            ),
            None => println!("explorer:    -"),
        }
    }
    for n in &notes {
        println!("note: {n}");
    }
    Ok(())
}
