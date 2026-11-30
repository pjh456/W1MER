//! Batch lifecycle: `batch-start`, `batch-end`, `ensure`, `role-join`,
//! `status`, `show`, `commits`, and the `next` scheduling helper.
//!
//! The ledger lives in `.w1mer/STATE.json` (CLI-maintained), never in the
//! orchestrator's memory. That is what keeps the protocol intact when the
//! orchestrator is compacted mid-run.

use anyhow::{anyhow, bail, Result};
use std::path::Path;

use crate::git::Git;
use crate::schema::Schema;
use crate::state::{self, BatchType, RoleInfo, State};
use crate::util::{now_iso, PLANNING_DIR};

pub struct StartArgs<'a> {
    pub task: &'a str,
    pub kind: BatchType,
    pub allow_dirty: bool,
    pub skip_gates: bool,
}

fn dirty_blocker(git: &Git<'_>) -> Result<Option<Vec<String>>> {
    let dirty = git.dirty(&[":(exclude).w1mer"])?;
    Ok(if dirty.is_empty() { None } else { Some(dirty) })
}

fn report_dirty(files: &[String]) -> String {
    let shown: Vec<String> = files.iter().take(10).cloned().collect();
    let more = if files.len() > 10 {
        format!(" (+{} more)", files.len() - 10)
    } else {
        String::new()
    };
    format!(
        "working tree is not clean:\n  {}{}\ncommit or stash before a batch boundary, \
         or pass --allow-dirty for an interrupted-batch recovery",
        shown.join("\n  "),
        more
    )
}

pub fn run_gates(cwd: &Path, commands: &[String]) -> Result<()> {
    for cmd in commands {
        println!("gate: {cmd}");
        let mut c = if cfg!(windows) {
            let mut c = std::process::Command::new("cmd");
            c.arg("/C").arg(cmd);
            c
        } else {
            let mut c = std::process::Command::new("sh");
            c.arg("-c").arg(cmd);
            c
        };
        let status = c
            .current_dir(cwd)
            .status()
            .map_err(|e| anyhow!("cannot run gate '{cmd}': {e}"))?;
        if !status.success() {
            bail!("gate failed: {cmd}");
        }
    }
    Ok(())
}

pub fn run_batch_start(cwd: &Path, schema: &Schema, args: &StartArgs<'_>) -> Result<()> {
    let git = Git::new(cwd);
    let head = git.head()?;
    if !args.allow_dirty {
        if let Some(files) = dirty_blocker(&git)? {
            bail!("{}", report_dirty(&files));
        }
    }
    if !args.skip_gates {
        run_gates(cwd, &schema.gates.batch_start)?;
    }

    let _guard = state::lock(cwd)?;
    let mut st = state::load(cwd)?;
    // The gate runs inside start_task and may refuse; only persist on success.
    state::start_task(&mut st, args.task, args.kind, &head, true)?;
    state::save_locked(cwd, &mut st)?;
    println!(
        "batch-start {}  base={}  type={}",
        args.task,
        git.short(&head),
        args.kind.as_str()
    );
    let epics = crate::cmd::roadmap_cmds::open_epics(cwd, schema)?;
    if epics.iter().any(|e| e == args.task) {
        eprintln!(
            "warning: task {} still has open descendants; an epic should be split before dispatch",
            args.task
        );
    }
    Ok(())
}

pub struct EndArgs<'a> {
    pub task: &'a str,
    pub allow_dirty: bool,
    pub skip_gates: bool,
}

pub fn run_batch_end(cwd: &Path, schema: &Schema, args: &EndArgs<'_>) -> Result<()> {
    if !args.skip_gates {
        run_gates(cwd, &schema.gates.batch_end)?;
    }
    let git = Git::new(cwd);
    if !args.allow_dirty {
        if let Some(files) = dirty_blocker(&git)? {
            bail!(
                "{}\nclosing a batch on a dirty tree means `end` would point at an older \
                 commit; commit the work first (or pass --allow-dirty)",
                report_dirty(&files)
            );
        }
    }
    let head = git.head()?;

    let _guard = state::lock(cwd)?;
    let mut st = state::load(cwd)?;
    if st.current.as_deref() != Some(args.task) {
        bail!(
            "task {} is not the current task (current: {})",
            args.task,
            st.current.as_deref().unwrap_or("-")
        );
    }
    let Some(entry) = st.tasks.get_mut(args.task) else {
        bail!("task {} not in STATE.json", args.task);
    };
    if entry.end.is_some() {
        println!("task {} already closed (no-op)", args.task);
        return Ok(());
    }
    let base = entry.base.clone().unwrap_or_default();
    entry.end = Some(head.clone());
    entry.ended = Some(now_iso());
    let warning = entry.annotate_delivery();
    state::save_locked(cwd, &mut st)?;
    println!("batch-end {}  end={}", args.task, git.short(&head));
    if let Some(w) = warning {
        eprintln!("warning: {w}");
    }
    if base == head {
        eprintln!("warning: no commits in this batch (end == base); was the work committed?");
    }
    let roadmap_status = task_status(cwd, args.task);
    match roadmap_status.as_deref() {
        Some(s) if s == "todo" || s == "issue" => eprintln!(
            "warning: task {} is still `{s}` in ROADMAP.md; run `w1mer set task {} --state done --effect \"...\"`",
            args.task, args.task
        ),
        None => eprintln!(
            "warning: task {} has no ROADMAP row; register the outcome or close its parent",
            args.task
        ),
        _ => {}
    }
    Ok(())
}

pub fn run_ensure(cwd: &Path, args: &StartArgs<'_>) -> Result<()> {
    // No dirty check and no completeness gate: a sub-agent joins its own task,
    // which is not "moving on". It may run while the implementer has in-flight
    // edits, so requiring a clean tree here would deadlock every main batch.
    let git = Git::new(cwd);
    let head = git.head()?;
    let _guard = state::lock(cwd)?;
    let mut st = state::load(cwd)?;
    state::start_task(&mut st, args.task, args.kind, &head, false)?;
    state::save_locked(cwd, &mut st)?;
    println!(
        "ensure {}  base={}  type={}",
        args.task,
        git.short(&head),
        args.kind.as_str()
    );
    Ok(())
}

pub fn run_role_join(cwd: &Path, task: &str, role: &str) -> Result<()> {
    let _guard = state::lock(cwd)?;
    let mut st = state::load(cwd)?;
    let Some(entry) = st.tasks.get_mut(task) else {
        bail!("task {task} not in STATE.json (run 'batch-start' or 'ensure' first)");
    };
    let expected = entry.kind.expected_roles();
    let recovery = entry.kind == BatchType::Main && role == "fixer";
    if !expected.contains(&role) && !recovery {
        bail!(
            "role '{role}' not expected for {} batch (expected: {})",
            entry.kind.as_str(),
            expected.join(", ")
        );
    }
    if entry.end.is_some() {
        bail!("task {task} already closed (end set); late join is a protocol violation");
    }
    let info = entry
        .roles
        .entry(role.to_string())
        .or_insert_with(RoleInfo::default);
    if info.joined {
        println!("role {role} already joined for {task} (no-op)");
        return Ok(());
    }
    info.joined = true;
    info.at = Some(now_iso());
    state::save_locked(cwd, &mut st)?;
    println!("role {role} joined for {task}");
    Ok(())
}

pub fn run_status(cwd: &Path, json: bool) -> Result<()> {
    let st = state::load(cwd)?;
    if json {
        println!("{}", serde_json::to_string_pretty(&status_json(&st))?);
        return Ok(());
    }
    let Some(cur) = st.current.clone() else {
        println!("no active batch (STATE.json empty)");
        return Ok(());
    };
    let Some(entry) = st.tasks.get(&cur) else {
        println!("current={cur} but no record in STATE.json");
        return Ok(());
    };
    let expected = entry.kind.expected_roles();
    println!("current: {cur}  (type={})", entry.kind.as_str());
    println!("  base: {}", entry.base.as_deref().unwrap_or("-"));
    println!("  end:  {}", entry.end.as_deref().unwrap_or("-"));
    for r in expected {
        let info = entry.roles.get(*r);
        let mark = if info.map(|i| i.joined).unwrap_or(false) {
            "ok     "
        } else {
            "MISSING"
        };
        println!(
            "  role {:<12} {}  {}",
            r,
            mark,
            info.and_then(|i| i.at.clone()).unwrap_or_default()
        );
    }
    for (r, i) in &entry.roles {
        if !expected.contains(&r.as_str()) && i.joined {
            println!(
                "  role {:<12} recovery  {}",
                r,
                i.at.clone().unwrap_or_default()
            );
        }
    }
    if let Some(d) = &entry.delivered_by {
        let missing = entry
            .missing_roles
            .as_ref()
            .map(|m| format!("  (missing: {})", m.join(", ")))
            .unwrap_or_default();
        println!("  delivered_by: {d}{missing}");
    }
    let missing = entry.missing_roles();
    if entry.end.is_none() {
        println!("  status: IN PROGRESS (end not set)");
    } else if !missing.is_empty() {
        println!(
            "  status: INCOMPLETE (missing roles: {})",
            missing.join(", ")
        );
    } else {
        println!("  status: COMPLETE");
    }
    Ok(())
}

fn status_json(st: &State) -> serde_json::Value {
    let Some(cur) = st.current.as_ref() else {
        return serde_json::json!({"current": null});
    };
    let entry = st.tasks.get(cur);
    serde_json::json!({
        "current": cur,
        "type": entry.map(|e| e.kind.as_str()),
        "base": entry.and_then(|e| e.base.clone()),
        "end": entry.and_then(|e| e.end.clone()),
        "missing_roles": entry.map(|e| e.missing_roles()).unwrap_or_default(),
        "delivered_by": entry.and_then(|e| e.delivered_by.clone()),
        "roles": entry.map(|e| e.roles.clone()).unwrap_or_default(),
        "in_progress": entry.map(|e| e.end.is_none()).unwrap_or(false),
    })
}

pub struct ShowArgs<'a> {
    pub task: &'a str,
    pub stat: bool,
    pub files: bool,
    pub file: Option<&'a str>,
    pub at: &'a str,
    pub lines: Option<(usize, usize)>,
    pub all_files: bool,
}

pub fn run_show(cwd: &Path, schema: &Schema, args: &ShowArgs<'_>) -> Result<()> {
    let st = state::load(cwd)?;
    let entry = st
        .tasks
        .get(args.task)
        .ok_or_else(|| anyhow!("task {} not in STATE.json", args.task))?;
    let base = entry.base.clone().ok_or_else(|| {
        anyhow!(
            "task {} has no base (run batch-start/ensure first)",
            args.task
        )
    })?;
    let end = entry.end.clone();
    let git = Git::new(cwd);

    if let Some(path) = args.file {
        let commit = if args.at == "base" {
            Some(&base)
        } else {
            end.as_ref()
        };
        let commit = commit.ok_or_else(|| {
            anyhow!(
                "task {} has no {} commit (in progress?)",
                args.task,
                args.at
            )
        })?;
        let content = git.show_file(commit, path)?;
        match args.lines {
            Some((a, b)) => {
                let lines: Vec<&str> = content.lines().collect();
                if a == 0 || a > lines.len() {
                    bail!(
                        "line range {a}:{b} outside {} ({} lines)",
                        path,
                        lines.len()
                    );
                }
                let b = b.min(lines.len());
                for line in &lines[a - 1..b] {
                    println!("{line}");
                }
            }
            None => print!("{content}"),
        }
        return Ok(());
    }

    let end = end.ok_or_else(|| {
        anyhow!(
            "task {} is in progress (end not set); nothing to show",
            args.task
        )
    })?;

    if args.files {
        for (added, deleted, path) in git.numstat(&base, &end)? {
            if !args.all_files && crate::util::excluded(&path, &schema.show_exclude) {
                continue;
            }
            println!("{added}\t{deleted}\t{path}");
        }
        return Ok(());
    }

    let diff = git.diff(&base, &end, args.stat)?;
    if args.all_files || schema.show_exclude.is_empty() || args.stat {
        if diff.trim().is_empty() {
            println!(
                "(no changes in {}..{} outside {PLANNING_DIR})",
                git.short(&base),
                git.short(&end)
            );
        } else {
            print!("{diff}");
        }
        return Ok(());
    }
    let filtered = filter_diff(&diff, &schema.show_exclude);
    if filtered.trim().is_empty() {
        println!(
            "(no changes in {}..{} outside {PLANNING_DIR} and show_exclude)",
            git.short(&base),
            git.short(&end)
        );
    } else {
        print!("{filtered}");
    }
    Ok(())
}

/// Drop whole `diff --git` blocks whose path matches an exclude pattern.
fn filter_diff(diff: &str, excludes: &[String]) -> String {
    let mut out = String::new();
    let mut first = true;
    for block in diff.split("\ndiff --git ") {
        let block = block.strip_prefix("diff --git ").unwrap_or(block);
        let path = block
            .strip_prefix("a/")
            .and_then(|rest| rest.split(' ').next())
            .unwrap_or("");
        if crate::util::excluded(path, excludes) {
            continue;
        }
        out.push_str(if first {
            "diff --git "
        } else {
            "\ndiff --git "
        });
        first = false;
        out.push_str(block);
    }
    out
}

pub fn run_commits(cwd: &Path, task: &str) -> Result<()> {
    let st = state::load(cwd)?;
    let entry = st
        .tasks
        .get(task)
        .ok_or_else(|| anyhow!("task {task} not in STATE.json"))?;
    let base = entry
        .base
        .as_deref()
        .ok_or_else(|| anyhow!("task {task} has no base"))?;
    let end = entry
        .end
        .as_deref()
        .ok_or_else(|| anyhow!("task {task} is in progress (end not set)"))?;
    let git = Git::new(cwd);
    let log = git.log_oneline(base, end)?;
    if log.trim().is_empty() {
        println!("(no commits in {}..{})", git.short(base), git.short(end));
    } else {
        print!("{log}");
    }
    Ok(())
}

fn task_status(cwd: &Path, id: &str) -> Option<String> {
    let text = std::fs::read_to_string(cmd_roadmap_path(cwd)).ok()?;
    crate::roadmap::all_rows(&text)
        .into_iter()
        .find(|r| r.id == id)
        .map(|r| r.status().to_string())
}

fn cmd_roadmap_path(cwd: &Path) -> std::path::PathBuf {
    cwd.join(PLANNING_DIR).join("ROADMAP.md")
}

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
        let text = std::fs::read_to_string(cmd_roadmap_path(cwd)).unwrap_or_default();
        crate::roadmap::all_rows(&text)
            .into_iter()
            .find(|r| &r.id == id)
    });

    let pick = crate::cmd::roadmap_cmds::top_pick(cwd, schema)?;
    let next_pick = crate::cmd::roadmap_cmds::nth_open(cwd, schema, 1)?;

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
        let text = std::fs::read_to_string(cmd_roadmap_path(cwd)).unwrap_or_default();
        crate::roadmap::all_rows(&text)
            .into_iter()
            .filter(|r| r.status() == "issue")
            .map(|r| r.id)
            .collect()
    };
    let epics = crate::cmd::roadmap_cmds::open_epics(cwd, schema)?;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diff_filter_drops_noise() {
        let diff =
            "diff --git a/Cargo.lock b/Cargo.lock\n+1\ndiff --git a/src/x.rs b/src/x.rs\n+2\n";
        let f = filter_diff(diff, &["Cargo.lock".into()]);
        assert!(!f.contains("Cargo.lock"));
        assert!(f.contains("src/x.rs"));
    }
}
