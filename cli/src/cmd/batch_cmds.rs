//! Batch lifecycle: `batch-start`, `batch-end`, `ensure`, `role-join`,
//! `status`, `show`, `commits`, and the `next` scheduling helper.
//!
//! The ledger lives in `.w1mer/STATE.json` (CLI-maintained), never in the
//! orchestrator's memory. That is what keeps the protocol intact when the
//! orchestrator is compacted mid-run.

use anyhow::{anyhow, bail, Result};
use std::collections::BTreeMap;
use std::path::Path;

use crate::git::Git;
use crate::schema::{PhaseEntry, Schema};
use crate::state::{self, BatchType, RoleInfo, State, TaskEntry};
use crate::util::now_iso;
use crate::wstore;

pub struct StartArgs<'a> {
    pub task: &'a str,
    pub kind: BatchType,
    pub allow_dirty: bool,
    pub skip_gates: bool,
}

pub(crate) fn dirty_blocker(git: &Git<'_>) -> Result<Option<Vec<String>>> {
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

/// The resolved commands of one phase of a gates/hooks table: role maps
/// contribute their `_` shared commands (no role is attached at batch
/// boundaries), bare lists come whole.
fn phase_commands(
    table: &BTreeMap<String, PhaseEntry>,
    phase: &str,
    role: Option<&str>,
) -> Vec<String> {
    table
        .get(phase)
        .map(|e| e.resolve(role).into_iter().map(str::to_string).collect())
        .unwrap_or_default()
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

/// Run the project's boundary hooks: best-effort actions, not verification
/// gates. A failing hook warns with the command and the exit code and the
/// batch continues — hooks clean up and prepare (pruning stale build
/// products, ...), they never block a boundary.
pub fn run_hooks(cwd: &Path, commands: &[String], phase: &str) {
    for cmd in commands {
        let status = if cfg!(windows) {
            std::process::Command::new("cmd")
                .arg("/C")
                .arg(cmd)
                .current_dir(cwd)
                .status()
        } else {
            std::process::Command::new("sh")
                .arg("-c")
                .arg(cmd)
                .current_dir(cwd)
                .status()
        };
        match status {
            Ok(s) if s.success() => {}
            Ok(s) => eprintln!(
                "warning: {phase} hook failed (exit {}): {cmd}",
                s.code().unwrap_or(-1)
            ),
            Err(e) => eprintln!("warning: {phase} hook cannot run: {cmd}: {e}"),
        }
    }
}

/// Stage the committed build's artifacts for the readers: one synchronous
/// copy per batch, keyed on the base commit recorded in the ledger, so
/// `ensure` re-entry never copies twice.
fn stage_artifacts(cwd: &Path, st: &mut State, task: &str, head: &str) -> Result<()> {
    let entry = st.tasks.get(task);
    let base = entry
        .and_then(|e| e.base.clone())
        .unwrap_or_else(|| head.to_string());
    let already = entry.and_then(|e| e.artifacts_copied.clone()) == Some(base.clone());
    crate::cmd::artifact::copy_for_batch(cwd, already)?;
    if let Some(entry) = st.tasks.get_mut(task) {
        entry.artifacts_copied = Some(base);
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
        let commands = phase_commands(&schema.gates, "batch_start", None);
        run_gates(cwd, &commands)?;
    }

    let _guard = state::lock(cwd)?;
    let mut st = state::load(cwd)?;
    let mut reset_retry = false;
    if let Some(entry) = st.tasks.get(args.task) {
        if entry.end.is_some() {
            // Retry exception: a closed incomplete batch with no commits
            // (`base == end`) and an open task in the task tree may be
            // restarted under the same id. This is the clean-tree interrupt
            // recovery path: relaunching the implementer redoes the task.
            // An incomplete batch with committed work, a completed batch, a
            // type mismatch, or a task that is no longer open still needs a
            // fresh sub-batch id so the old ledger record stays immutable.
            let task_still_open = {
                let task_def = schema.types.get("task");
                crate::cmd::roadmap_cmds::task_status(cwd, args.task)
                    .as_deref()
                    .map(|s| {
                        task_def
                            .map(|t| t.is_open_state(s))
                            .unwrap_or(matches!(s, "todo" | "issue"))
                    })
                    .unwrap_or(false)
            };
            let retryable = entry.kind == args.kind
                && entry.delivered_by.as_deref() == Some("incomplete")
                && entry.base.is_some()
                && entry.base == entry.end
                && task_still_open;
            if !retryable {
                bail!(
                    "task {} is already closed (end set); repair it via a new sub-id instead",
                    args.task
                );
            }
            reset_retry = true;
        } else if entry.kind != args.kind {
            bail!(
                "task {} is already recorded as a {} batch; requested {} — \
                 use the recorded type, or repair it via a new sub-id",
                args.task,
                entry.kind.as_str(),
                args.kind.as_str()
            );
        }
    }
    if reset_retry {
        // Discard all role joins and delivery markers so the new attempt must
        // gather its expected roles again; `start_task` then records the fresh
        // base at the current HEAD.
        st.tasks
            .insert(args.task.to_string(), TaskEntry::new(args.kind));
    }
    // The gate runs inside start_task and may refuse; only persist on success.
    state::start_task(&mut st, args.task, args.kind, &head, true)?;
    // Hooks run after the dirty check and before the artifact copy: the
    // cleanup they do (pruning stale build products, ...) is what the copy
    // engine then sees. A failing hook warns and never blocks the batch.
    let hook_commands = phase_commands(&schema.hooks, "batch_start", None);
    run_hooks(cwd, &hook_commands, "batch_start");
    // The copy must finish before batch-start returns: the new implementer's
    // first build must not interleave with it.
    stage_artifacts(cwd, &mut st, args.task, &head)?;
    // Batch boundaries are the safe place to catch up a stale doc graph:
    // `.w1mer/` is excluded from the dirty check, and agents routinely forget
    // the explicit `w1mer build` before committing.
    crate::cmd::build::build_inner_quiet(cwd, schema)?;
    state::save_locked(cwd, &mut st)?;
    println!(
        "batch-start {}  base={}  type={}",
        args.task,
        git.short(&head),
        args.kind.as_str()
    );
    wstore::commit_paths(
        cwd,
        &format!("batch-start: {} base={}", args.task, git.short(&head)),
        &["STATE.json", "doc_graph.json"],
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
        let commands = phase_commands(&schema.gates, "batch_end", None);
        run_gates(cwd, &commands)?;
    }
    // Hooks run after the gates pass: the verification said the boundary is
    // safe to cross, the hooks do the follow-up actions. A failing hook
    // warns and never blocks the batch.
    let hook_commands = phase_commands(&schema.hooks, "batch_end", None);
    run_hooks(cwd, &hook_commands, "batch_end");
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
    // Close the batch with the doc graph already up to date. The build
    // writes only `.w1mer/`, which the dirty check above ignores.
    crate::cmd::build::build_inner_quiet(cwd, schema)?;
    state::save_locked(cwd, &mut st)?;
    println!("batch-end {}  end={}", args.task, git.short(&head));
    wstore::commit_paths(
        cwd,
        &format!("batch-end: {} end={}", args.task, git.short(&head)),
        &["STATE.json", "doc_graph.json"],
    );
    if let Some(w) = warning {
        eprintln!("warning: {w}");
    }
    if base == head {
        eprintln!("warning: no commits in this batch (end == base); was the work committed?");
    }
    let task_status = crate::cmd::roadmap_cmds::task_status(cwd, args.task);
    let task_def = schema.types.get("task");
    let still_open = |s: &str| {
        task_def
            .map(|t| t.is_open_state(s))
            .unwrap_or(matches!(s, "todo" | "issue"))
    };
    match task_status.as_deref() {
        Some(s) if still_open(s) => eprintln!(
            "warning: task {} is still `{s}` in tasks/; run `w1mer set task {} --state done --effect \"...\"`",
            args.task, args.task
        ),
        None => eprintln!(
            "warning: task {} has no task file in tasks/; register the outcome or close its parent",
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
    // Re-entrant `ensure` only refreshes the ledger timestamp; committing on
    // every sub-agent startup would drown the archive history in no-ops.
    let sig_before = state_signature(cwd);
    let _guard = state::lock(cwd)?;
    let mut st = state::load(cwd)?;
    if let Some(entry) = st.tasks.get(args.task) {
        if entry.end.is_some() {
            bail!(
                "task {} is already closed (end set); it cannot be rejoined",
                args.task
            );
        }
        if entry.kind != args.kind {
            eprintln!(
                "warning: ensure {} requested type {}, but STATE.json records {}; \
                 keeping the recorded type",
                args.task,
                args.kind.as_str(),
                entry.kind.as_str()
            );
        }
    }
    state::start_task(&mut st, args.task, args.kind, &head, false)?;
    // `ensure` is the idempotent alias of `batch-start`: a task that already
    // had its copy (the orchestrator ran batch-start) keeps it; one that
    // never did (compacted orchestrator) gets it now.
    stage_artifacts(cwd, &mut st, args.task, &head)?;
    state::save_locked(cwd, &mut st)?;
    println!(
        "ensure {}  base={}  type={}",
        args.task,
        git.short(&head),
        args.kind.as_str()
    );
    if state_signature(cwd) != sig_before {
        wstore::commit_paths(cwd, &format!("ensure: {}", args.task), &["STATE.json"]);
    }
    Ok(())
}

/// STATE.json without its `updated` timestamp: the churn-free identity of a
/// ledger, used to tell a real `ensure` change from a timestamp refresh.
fn state_signature(cwd: &Path) -> Option<String> {
    let text = std::fs::read_to_string(state::state_path(cwd)).ok()?;
    let mut value: serde_json::Value = serde_json::from_str(&text).ok()?;
    if let Some(obj) = value.as_object_mut() {
        obj.remove("updated");
    }
    serde_json::to_string(&value).ok()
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
    wstore::commit_paths(cwd, &format!("role-join: {task} {role}"), &["STATE.json"]);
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
