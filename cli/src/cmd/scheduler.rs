//! The `next` scheduler: who reviews, who implements, who explores.
//!
//! Everything here is derived from the archive and the ledger plus a few git
//! probes; keeping it separate from the lifecycle commands makes the decision
//! table testable on its own.

use anyhow::Result;
use std::path::Path;

use crate::cmd::batch_cmds::dirty_blocker;
use crate::cmd::roadmap_cmds::{self, task_status};
use crate::git::Git;
use crate::schema::Schema;
use crate::state;
use crate::util::PLANNING_DIR;

/// Scheduler for the orchestrator: who reviews, who implements, who explores.
/// Removes the arithmetic that a small orchestrator model gets wrong after a
/// context compaction.
pub fn run_next(cwd: &Path, schema: &Schema, json: bool) -> Result<()> {
    let st = state::load(cwd)?;
    let notes = Vec::new();
    let mut notes = notes;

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

    // Most recently ended batch = the one the reviewer looks at.
    let prev = st
        .tasks
        .iter()
        .filter(|(_, e)| e.end.is_some())
        .max_by(|a, b| a.1.ended.cmp(&b.1.ended))
        .map(|(id, e)| (id.clone(), e.kind));
    // The fixer repairs `prev` (the task whose review found issues), never the
    // top-priority open row: `pick` can be an unrelated task with a higher defer.
    let prev_row = prev.as_ref().and_then(|(id, _)| {
        let text = std::fs::read_to_string(roadmap_cmds::roadmap_path(cwd)).unwrap_or_default();
        crate::roadmap::all_rows(&text)
            .into_iter()
            .find(|r| &r.id == id)
    });

    let pick = roadmap_cmds::top_pick(cwd, schema)?;
    let next_pick = roadmap_cmds::nth_open(cwd, schema, 1)?;

    let prev_status = prev.as_ref().and_then(|(id, _)| task_status(cwd, id));

    let mode = if prev_status.as_deref() == Some("issue") {
        "sub"
    } else if pick.is_some() || prev.is_some() {
        "main"
    } else {
        "idle"
    };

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

    let reviewer = if mode == "sub" {
        prev.as_ref().map(|(id, _)| {
            let review = format!("review/R_{}.md", id.replace('.', "_"));
            serde_json::json!({
                "task": id,
                "status": "issue",
                "review_doc": review,
                "exists": cwd.join(PLANNING_DIR).join(format!("review/R_{}.md", id.replace('.', "_"))).exists(),
            })
        })
    } else {
        prev.as_ref()
            .filter(|(id, _)| task_status(cwd, id).as_deref() == Some("done"))
            .map(|(id, _)| {
                let review = format!("review/R_{}.md", id.replace('.', "_"));
                serde_json::json!({
                    "task": id,
                    "status": "done",
                    "review_doc": review,
                    "exists": cwd.join(PLANNING_DIR).join(format!("review/R_{}.md", id.replace('.', "_"))).exists(),
                })
            })
    };

    let slot = |row: &Option<crate::roadmap::TaskRow>| -> serde_json::Value {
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

    let payload = serde_json::json!({
        "mode": mode,
        "batch_type": if mode == "sub" { "sub" } else { "main" },
        "target": if mode == "sub" { prev.as_ref().map(|(id, _)| id.clone()) } else { pick.as_ref().map(|r| r.id.clone()) },
        "reviewer": reviewer,
        "implementer": if mode == "sub" { serde_json::Value::Null } else { slot(&pick) },
        "fixer": if mode == "sub" { slot(&prev_row) } else { serde_json::Value::Null },
        "explorer": slot(&next_pick),
        "notes": notes,
    });

    if json {
        println!("{}", serde_json::to_string_pretty(&payload)?);
        return Ok(());
    }

    println!("mode: {mode}");
    if let Some(rev) = &reviewer {
        let s = |k: &str| rev[k].as_str().unwrap_or("-").to_string();
        println!(
            "reviewer:    {}  (status={}, review_doc={})",
            s("task"),
            s("status"),
            s("review_doc")
        );
    } else {
        println!("reviewer:    -");
    }
    if mode == "sub" {
        match prev.as_ref() {
            Some((id, _)) => println!("fixer:       {id}  (repair the issues review)"),
            None => println!("fixer:       -"),
        }
    } else {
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
    for n in &notes {
        println!("note: {n}");
    }
    Ok(())
}
