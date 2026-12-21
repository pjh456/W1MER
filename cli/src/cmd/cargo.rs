//! `w1mer cargo <args>`: cargo with an isolated target directory.
//!
//! Readers (reviewer, explorer) must not build into the implementer's
//! shared `target/`. This wrapper injects `CARGO_TARGET_DIR` (default
//! `/tmp/w1mer-reader-target`) when the caller did not set one, then hands
//! the process over to cargo. Chained commands can appear anywhere:
//! `w1mer cargo build --release && target/...` just works, because the env
//! var rides along with the exec'd process.

#[cfg(not(unix))]
use anyhow::Context;
use anyhow::Result;

/// Isolated build directory readers use when `CARGO_TARGET_DIR` is unset.
pub const READER_TARGET_DIR: &str = "/tmp/w1mer-reader-target";

pub fn run_cargo(args: &[String]) -> Result<i32> {
    let mut cmd = std::process::Command::new("cargo");
    if std::env::var_os("CARGO_TARGET_DIR").is_none() {
        cmd.env("CARGO_TARGET_DIR", READER_TARGET_DIR);
    }
    cmd.args(args);

    // Unix: replace this process so signals and exit codes pass through.
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let err = cmd.exec();
        Err(anyhow::anyhow!("cannot exec cargo: {err}"))
    }
    // Windows: no exec; run and propagate the exit code.
    #[cfg(not(unix))]
    {
        let status = cmd.status().context("cannot run cargo (is it on PATH?)")?;
        Ok(status.code().unwrap_or(1))
    }
}
