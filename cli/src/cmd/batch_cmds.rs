//! Batch lifecycle: `batch-start`, `batch-end`, `ensure`, `role-join`,
//! `role-done`, `status`, `show`, `commits`, and the `next` scheduling helper.
//!
//! The ledger lives in `.w1mer/STATE.json` (CLI-maintained), never in the
//! orchestrator's memory. That is what keeps the protocol intact when the
//! orchestrator is compacted mid-run.

use anyhow::{bail, Result};
use std::path::Path;

use crate::git::Git;
use crate::schema::Schema;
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

/// One lifecycle phase run: `Gate` commands verify the boundary (any
/// failure stops it), `GateAll` verifies with the same authority but runs
/// every command and reports all failures at once, `Hook` commands are
/// best-effort follow-up actions (failures warn and the boundary continues).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PhaseMode {
    Gate,
    GateAll,
    Hook,
}

impl PhaseMode {
    /// The one-line-per-command stdout prefix of the mode.
    fn label(&self) -> &'static str {
        match self {
            PhaseMode::Gate | PhaseMode::GateAll => "gate",
            PhaseMode::Hook => "hook",
        }
    }
}

/// Run one phase of the project's gates (or hooks) from schema.yaml,
/// resolved for `role`: the `_` shared commands first, then the role's.
/// Every command runs in the project root with `W1MER_PHASE`, `W1MER_TASK`,
/// `W1MER_ROLE` (role phases only), `W1MER_TASK_DIR` and `W1MER_BASE` in
/// its environment. Command output is captured: one line per command is
/// printed, and a failing command additionally prints its output tail.
/// Gates bail on the first failure; GateAll runs everything and bails once
/// with all failures; hooks warn per failure, run everything and always
/// succeed. An empty phase passes silently.
pub fn run_phase(
    cwd: &Path,
    phase: &str,
    role: Option<&str>,
    mode: PhaseMode,
    task: Option<&str>,
    base: Option<&str>,
) -> Result<()> {
    let schema = match Schema::load(cwd) {
        Ok(s) => s,
        // Hooks never block a boundary, not even over a broken schema.
        Err(e) if mode == PhaseMode::Hook => {
            eprintln!("warning: {phase} hooks skipped: {e}");
            return Ok(());
        }
        Err(e) => return Err(e),
    };
    let table = match mode {
        PhaseMode::Gate | PhaseMode::GateAll => &schema.gates,
        PhaseMode::Hook => &schema.hooks,
    };
    let commands: Vec<String> = table
        .get(phase)
        .map(|e| e.resolve(role).into_iter().map(str::to_string).collect())
        .unwrap_or_default();
    if commands.is_empty() {
        return Ok(());
    }
    let task_dir = task
        .map(|t| crate::tasks::tree_under(&crate::tasks::dir(cwd), t))
        .filter(|p| p.is_dir())
        .map(|p| p.display().to_string())
        .unwrap_or_default();
    let base = base.unwrap_or("");
    // GateAll collects every failure (command, exit code, output tail) and
    // reports them together after the loop; Gate/Hook act per command.
    let mut failures: Vec<(String, Option<i32>, Vec<String>)> = Vec::new();
    for cmd in &commands {
        println!("{}: {cmd}", mode.label());
        let mut c = if cfg!(windows) {
            let mut c = std::process::Command::new("cmd");
            c.arg("/C").arg(cmd);
            c
        } else {
            let mut c = std::process::Command::new("sh");
            c.arg("-c").arg(cmd);
            c
        };
        c.current_dir(cwd)
            .env("W1MER_PHASE", phase)
            .env("W1MER_TASK", task.unwrap_or(""))
            .env("W1MER_TASK_DIR", &task_dir)
            .env("W1MER_BASE", base);
        if matches!(phase, "role_start" | "role_done") {
            c.env("W1MER_ROLE", role.unwrap_or(""));
        }
        match c.output() {
            Err(e) => match mode {
                PhaseMode::Gate => bail!("cannot run gate '{cmd}': {e}"),
                PhaseMode::GateAll => {
                    failures.push((cmd.clone(), None, vec![format!("cannot run: {e}")]))
                }
                PhaseMode::Hook => eprintln!("warning: {phase} hook cannot run: {cmd}: {e}"),
            },
            Ok(out) if out.status.success() => {}
            Ok(out) => {
                let code = out.status.code().unwrap_or(-1);
                let tail = output_tail(&out.stdout, &out.stderr);
                match mode {
                    PhaseMode::Gate => {
                        eprintln!("gate failed: {cmd} (exit {code})");
                        print_tail(&tail);
                        bail!("gate failed: {cmd} (exit {code})");
                    }
                    PhaseMode::GateAll => failures.push((cmd.clone(), Some(code), tail)),
                    PhaseMode::Hook => {
                        eprintln!("warning: {phase} hook failed (exit {code}): {cmd}");
                        print_tail(&tail);
                    }
                }
            }
        }
    }
    if !failures.is_empty() {
        for (cmd, code, tail) in &failures {
            match code {
                Some(code) => eprintln!("gate failed: {cmd} (exit {code})"),
                None => eprintln!("gate failed: {cmd}"),
            }
            print_tail(tail);
        }
        let list: Vec<String> = failures
            .iter()
            .map(|(cmd, code, _)| match code {
                Some(code) => format!("{cmd} (exit {code})"),
                None => format!("{cmd} (cannot run)"),
            })
            .collect();
        bail!("gate failed: {}", list.join("; "));
    }
    Ok(())
}

/// The last 20 lines of a command's captured output for failure reports.
fn output_tail(stdout: &[u8], stderr: &[u8]) -> Vec<String> {
    let mut lines: Vec<String> = String::from_utf8_lossy(stdout)
        .lines()
        .map(str::to_string)
        .chain(String::from_utf8_lossy(stderr).lines().map(str::to_string))
        .collect();
    while lines.last().is_some_and(|l| l.trim().is_empty()) {
        lines.pop();
    }
    if lines.len() > 20 {
        lines.drain(..lines.len() - 20);
    }
    lines
}

fn print_tail(tail: &[String]) {
    for line in tail {
        eprintln!("  {line}");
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
        run_phase(
            cwd,
            "batch_start",
            None,
            PhaseMode::Gate,
            Some(args.task),
            Some(&head),
        )?;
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
    run_phase(
        cwd,
        "batch_start",
        None,
        PhaseMode::Hook,
        Some(args.task),
        Some(&head),
    )?;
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
    // Best-effort ledger read for the phase env: a missing/corrupt ledger
    // just means an empty base.
    let base = state::load(cwd)
        .ok()
        .and_then(|st| st.tasks.get(args.task).and_then(|e| e.base.clone()));
    if !args.skip_gates {
        run_phase(
            cwd,
            "batch_end",
            None,
            PhaseMode::Gate,
            Some(args.task),
            base.as_deref(),
        )?;
    }
    // Hooks run after the gates pass: the verification said the boundary is
    // safe to cross, the hooks do the follow-up actions. A failing hook
    // warns and never blocks the batch.
    run_phase(
        cwd,
        "batch_end",
        None,
        PhaseMode::Hook,
        Some(args.task),
        base.as_deref(),
    )?;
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
    // Validate under the lock and read the base for the gate env, then let
    // the lock go: the role_start script may run for minutes, and holding
    // the ledger lock would freeze every other batch command.
    let base = {
        let _guard = state::lock(cwd)?;
        let st = state::load(cwd)?;
        let Some(entry) = st.tasks.get(task) else {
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
        if entry.roles.get(role).map(|i| i.joined).unwrap_or(false) {
            println!("role {role} already joined for {task} (no-op)");
            return Ok(());
        }
        entry.base.clone()
    };
    run_phase(
        cwd,
        "role_start",
        Some(role),
        PhaseMode::Gate,
        Some(task),
        base.as_deref(),
    )?;
    // Re-take the lock and re-validate: the gate may have taken minutes, and
    // meanwhile the task could be closed or the role joined by a concurrent
    // startup.
    let _guard = state::lock(cwd)?;
    let mut st = state::load(cwd)?;
    let Some(entry) = st.tasks.get_mut(task) else {
        bail!("task {task} not in STATE.json (run 'batch-start' or 'ensure' first)");
    };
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
    drop(_guard);
    // The hook runs after the join is committed: best-effort follow-up,
    // never blocks, and outside the lock like every other script.
    run_phase(
        cwd,
        "role_start",
        Some(role),
        PhaseMode::Hook,
        Some(task),
        base.as_deref(),
    )?;
    Ok(())
}

pub fn run_role_done(cwd: &Path, task: &str, role: &str, skip_gates: bool) -> Result<()> {
    // Validate under the lock and read the base for the gate env, then let
    // the lock go: the exit checklist may run for minutes.
    let base = {
        let _guard = state::lock(cwd)?;
        let st = state::load(cwd)?;
        let Some(entry) = st.tasks.get(task) else {
            bail!("task {task} not in STATE.json (run 'batch-start' or 'ensure' first)");
        };
        if entry.end.is_some() {
            bail!("task {task} already closed (end set); late done is a protocol violation");
        }
        let expected = entry.kind.expected_roles();
        let recovery = entry.kind == BatchType::Main && role == "fixer";
        if !expected.contains(&role) && !recovery {
            bail!(
                "role '{role}' not expected for {} batch (expected: {})",
                entry.kind.as_str(),
                expected.join(", ")
            );
        }
        if entry.roles.get(role).map(|i| i.done).unwrap_or(false) {
            println!("role {role} already done for {task} (no-op)");
            return Ok(());
        }
        entry.base.clone()
    };
    if !skip_gates {
        // The exit checklist runs every command and reports all failures at
        // once: the role wants the full picture, not just the first failure.
        run_phase(
            cwd,
            "role_done",
            Some(role),
            PhaseMode::GateAll,
            Some(task),
            base.as_deref(),
        )?;
    }
    // Re-take the lock and re-validate: the task may have been closed while
    // the checklist ran.
    let _guard = state::lock(cwd)?;
    let mut st = state::load(cwd)?;
    let Some(entry) = st.tasks.get_mut(task) else {
        bail!("task {task} not in STATE.json (run 'batch-start' or 'ensure' first)");
    };
    if entry.end.is_some() {
        bail!("task {task} already closed (end set); late done is a protocol violation");
    }
    let info = entry
        .roles
        .entry(role.to_string())
        .or_insert_with(RoleInfo::default);
    // Implicit join: forgetting the startup report must not block the exit
    // report.
    if !info.joined {
        info.joined = true;
        info.at = Some(now_iso());
    }
    info.done = true;
    info.done_at = Some(now_iso());
    state::save_locked(cwd, &mut st)?;
    println!("role {role} done for {task}");
    wstore::commit_paths(cwd, &format!("role-done: {task} {role}"), &["STATE.json"]);
    drop(_guard);
    // The hook runs after the done is committed: best-effort follow-up,
    // never blocks, and outside the lock like every other script.
    run_phase(
        cwd,
        "role_done",
        Some(role),
        PhaseMode::Hook,
        Some(task),
        base.as_deref(),
    )?;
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
        // Three-state visibility: DONE (finished), WORKING (joined, not
        // done), MISSING (never joined).
        let mark = match info {
            Some(i) if i.done => "DONE   ",
            Some(i) if i.joined => "WORKING",
            _ => "MISSING",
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
    let missing = entry.not_done_roles();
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
        "not_done_roles": entry.map(|e| e.not_done_roles()).unwrap_or_default(),
        "delivered_by": entry.and_then(|e| e.delivered_by.clone()),
        "roles": entry.map(|e| e.roles.clone()).unwrap_or_default(),
        "in_progress": entry.map(|e| e.end.is_none()).unwrap_or(false),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCHEMA: &str = r#"types:
  task:
    dir: tasks
    id: "{seq:02}"
gates:
  batch_start:
    - "echo started > gate_marker.txt"
    - "sh -c 'exit 3'"
  role_done:
    _: ["echo shared"]
    implementer: ["echo $W1MER_ROLE:$W1MER_PHASE:$W1MER_BASE:$W1MER_TASK_DIR > env_marker.txt"]
hooks:
  batch_end:
    - "sh -c 'exit 1'"
"#;

    /// A minimal project: the schema above plus one task tree so that
    /// `W1MER_TASK_DIR` resolves.
    fn project() -> (tempfile::TempDir, std::path::PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let cwd = tmp.path().to_path_buf();
        std::fs::create_dir_all(cwd.join(".w1mer/tasks/01")).unwrap();
        std::fs::write(cwd.join(".w1mer/schema.yaml"), SCHEMA).unwrap();
        (tmp, cwd)
    }

    #[test]
    fn gate_mode_runs_earlier_commands_then_bails_on_failure() {
        let (_tmp, cwd) = project();
        let err = run_phase(&cwd, "batch_start", None, PhaseMode::Gate, None, None)
            .unwrap_err()
            .to_string();
        assert!(err.contains("gate failed"), "{err}");
        assert!(err.contains("exit 3"), "{err}");
        assert!(
            cwd.join("gate_marker.txt").is_file(),
            "the command before the failure did not run"
        );
    }

    #[test]
    fn hook_mode_runs_everything_and_never_blocks() {
        let (_tmp, cwd) = project();
        // The only batch_end hook fails; the phase still succeeds.
        run_phase(&cwd, "batch_end", None, PhaseMode::Hook, None, None).unwrap();
    }

    #[test]
    fn an_empty_phase_passes_silently() {
        let (_tmp, cwd) = project();
        // Neither table declares `role_start` (gates) or `batch_start`
        // (hooks); both phases pass without running anything.
        run_phase(&cwd, "role_start", None, PhaseMode::Gate, None, None).unwrap();
        run_phase(&cwd, "batch_start", None, PhaseMode::Hook, None, None).unwrap();
    }

    #[test]
    fn role_phases_resolve_shared_and_named_commands_and_inject_env() {
        let (_tmp, cwd) = project();
        run_phase(
            &cwd,
            "role_done",
            Some("implementer"),
            PhaseMode::Gate,
            Some("01"),
            Some("abc123"),
        )
        .unwrap();
        // `_` runs before the named role; the env marker is written by the
        // role command and carries the injected values.
        let task_dir = crate::tasks::dir(&cwd).join("01");
        let env = std::fs::read_to_string(cwd.join("env_marker.txt")).unwrap();
        assert_eq!(
            env.trim(),
            format!("implementer:role_done:abc123:{}", task_dir.display())
        );
    }

    #[test]
    fn gate_all_runs_every_command_then_reports_all_failures() {
        let tmp = tempfile::tempdir().unwrap();
        let cwd = tmp.path().to_path_buf();
        std::fs::create_dir_all(cwd.join(".w1mer")).unwrap();
        std::fs::write(
            cwd.join(".w1mer/schema.yaml"),
            r#"types:
  task:
    dir: tasks
    id: "{seq:02}"
gates:
  role_done:
    - "touch ran1.txt"
    - "touch ran2.txt; exit 3"
    - "touch ran3.txt"
    - "touch ran4.txt; exit 7"
"#,
        )
        .unwrap();
        let err = run_phase(
            &cwd,
            "role_done",
            Some("fixer"),
            PhaseMode::GateAll,
            None,
            None,
        )
        .unwrap_err()
        .to_string();
        // Both failures appear in the error, and every command ran: the
        // markers prove it.
        assert!(err.contains("exit 3"), "{err}");
        assert!(err.contains("exit 7"), "{err}");
        for marker in ["ran1.txt", "ran2.txt", "ran3.txt", "ran4.txt"] {
            assert!(cwd.join(marker).is_file(), "{marker} never ran");
        }
    }

    /// A minimal project whose ledger carries one open main batch with the
    /// given role map; the `role_done` gate appends to `marker.txt`, the
    /// hook to `hook_marker.txt`.
    fn ledger_project(roles: serde_json::Value) -> (tempfile::TempDir, std::path::PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let cwd = tmp.path().to_path_buf();
        std::fs::create_dir_all(cwd.join(".w1mer/tasks/01")).unwrap();
        std::fs::write(
            cwd.join(".w1mer/schema.yaml"),
            r#"types:
  task:
    dir: tasks
    id: "{seq:02}"
gates:
  role_done:
    implementer: ["echo gate >> marker.txt"]
hooks:
  role_done:
    implementer: ["echo hook >> hook_marker.txt"]
"#,
        )
        .unwrap();
        let st = serde_json::json!({
            "updated": null,
            "current": "01",
            "tasks": {
                "01": {
                    "type": "main",
                    "base": "abc1234",
                    "roles": roles
                }
            }
        });
        std::fs::write(
            cwd.join(".w1mer/STATE.json"),
            serde_json::to_string_pretty(&st).unwrap() + "\n",
        )
        .unwrap();
        (tmp, cwd)
    }

    #[test]
    fn role_done_records_done_and_runs_checklist_and_hook() {
        let (_tmp, cwd) = ledger_project(serde_json::json!({
            "implementer": {"joined": true, "at": "t0"}
        }));
        run_role_done(&cwd, "01", "implementer", false).unwrap();
        let st: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(cwd.join(".w1mer/STATE.json")).unwrap())
                .unwrap();
        let role = &st["tasks"]["01"]["roles"]["implementer"];
        assert_eq!(role["joined"], serde_json::json!(true));
        assert_eq!(role["done"], serde_json::json!(true));
        assert!(role["done_at"].is_string(), "{role}");
        // The checklist and the hook both ran.
        assert_eq!(
            std::fs::read_to_string(cwd.join("marker.txt"))
                .unwrap()
                .trim(),
            "gate"
        );
        assert_eq!(
            std::fs::read_to_string(cwd.join("hook_marker.txt"))
                .unwrap()
                .trim(),
            "hook"
        );
    }

    #[test]
    fn role_done_noop_short_circuits_before_the_checklist() {
        let (_tmp, cwd) = ledger_project(serde_json::json!({
            "implementer": {"joined": true, "at": "t0"}
        }));
        run_role_done(&cwd, "01", "implementer", false).unwrap();
        assert_eq!(
            std::fs::read_to_string(cwd.join("marker.txt"))
                .unwrap()
                .trim(),
            "gate"
        );
        // The second call short-circuits: the checklist runs only once.
        run_role_done(&cwd, "01", "implementer", false).unwrap();
        assert_eq!(
            std::fs::read_to_string(cwd.join("marker.txt"))
                .unwrap()
                .trim(),
            "gate"
        );
    }
}
