//! `w1mer gate`: run the project-declared phase gates on demand.
//!
//! Gates are optional. A project that declares none keeps the generic CLI
//! behaviour; a project that declares them gets them enforced by
//! `batch-start` / `batch-end` without the orchestrator having to remember.

use anyhow::{bail, Result};
use std::path::Path;

use crate::schema::{Schema, PHASES};
use crate::state;

pub fn run(cwd: &Path, _schema: &Schema, phase: &str, role: Option<&str>) -> Result<()> {
    let phase = match phase {
        "start" => "batch_start",
        "end" => "batch_end",
        other => other,
    };
    if !PHASES.contains(&phase) {
        bail!("unknown gate phase '{phase}' (use {})", PHASES.join(", "));
    }
    // Best-effort context for the phase env: the current task and its base
    // commit from the ledger; a fresh project simply has neither.
    let ledger = state::load(cwd).ok();
    let task = ledger.as_ref().and_then(|st| st.current.clone());
    let base = task
        .as_deref()
        .and_then(|t| ledger.as_ref().and_then(|st| st.tasks.get(t)))
        .and_then(|e| e.base.clone());
    crate::cmd::batch_cmds::run_phase(
        cwd,
        phase,
        role,
        crate::cmd::batch_cmds::PhaseMode::Gate,
        task.as_deref(),
        base.as_deref(),
    )
}
