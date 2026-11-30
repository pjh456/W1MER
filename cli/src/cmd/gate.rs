//! `w1mer gate`: run the project-declared boundary gates on demand.
//!
//! Gates are optional. A project that declares none keeps the generic CLI
//! behaviour; a project that declares them gets them enforced by
//! `batch-start` / `batch-end` without the orchestrator having to remember.

use anyhow::{bail, Result};
use std::path::Path;

use crate::schema::Schema;

pub fn run(cwd: &Path, schema: &Schema, phase: &str) -> Result<()> {
    let commands = match phase {
        "batch_start" | "start" => &schema.gates.batch_start,
        "batch_end" | "end" => &schema.gates.batch_end,
        other => bail!("unknown gate phase '{other}' (use batch_start or batch_end)"),
    };
    if commands.is_empty() {
        println!("no gates declared for {phase}");
        return Ok(());
    }
    crate::cmd::batch_cmds::run_gates(cwd, commands)
}
