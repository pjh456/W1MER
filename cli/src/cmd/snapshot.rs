//! `w1mer snapshot <task>`: check the task's end commit out into
//! `.w1mer/snapshots/<task>`, the reader's stable source tree.
//!
//! The snapshot is the committed state in worktree form — the complement of
//! `show`, which reads git objects. Readers (reviewer in particular) read
//! here instead of the working tree, so the implementer's in-flight edits
//! stay invisible. `--prune` removes the worktrees of closed tasks; a
//! snapshot is cheap to recreate, so pruning never loses information.

use anyhow::{bail, Context, Result};
use std::path::{Path, PathBuf};

use crate::git::Git;
use crate::state;
use crate::util::PLANNING_DIR;

fn snapshots_dir(cwd: &Path) -> PathBuf {
    cwd.join(PLANNING_DIR).join("snapshots")
}

pub fn run_snapshot(cwd: &Path, task: &str, prune: bool) -> Result<()> {
    let snaps = snapshots_dir(cwd);
    if prune {
        return prune_closed(cwd, &snaps);
    }
    let entry = state::find_entry(cwd, task)?
        .ok_or_else(|| anyhow::anyhow!("task {task} not in STATE.json or STATE_ARCHIVE.json"))?;
    let end = entry.end.as_deref().ok_or_else(|| {
        anyhow::anyhow!("task {task} is in progress (end not set); nothing to snapshot")
    })?;
    let path = snaps.join(task);
    let git = Git::new(cwd);

    // Idempotent: the worktree already at the end commit is used as is.
    if path.is_dir() {
        let head = git_in(&path, &["rev-parse", "HEAD"]).ok();
        if head.as_deref() == Some(end) {
            println!("{}", path.display());
            return Ok(());
        }
        // Wrong commit checked out (or hand-made directory): rebuild it.
        let _ = git.run(&["worktree", "remove", "--force", &path_str(&path)]);
        let _ = std::fs::remove_dir_all(&path);
    }
    // Stale metadata from removed worktrees would make `worktree add` fail.
    let _ = git.run(&["worktree", "prune"]);
    std::fs::create_dir_all(&snaps).context("cannot create the snapshots directory")?;
    git.run(&["worktree", "add", "--detach", &path_str(&path), end])?;
    println!("{}", path.display());
    Ok(())
}

/// Remove the worktrees of tasks that are closed (or no longer known).
/// The current task has no `end`, so an in-progress snapshot survives.
fn prune_closed(cwd: &Path, snaps: &Path) -> Result<()> {
    let Ok(rd) = std::fs::read_dir(snaps) else {
        println!("prune: no snapshots to clean");
        return Ok(());
    };
    let git = Git::new(cwd);
    let mut removed = 0usize;
    let mut names: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
    names.sort();
    for path in names {
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let known = state::find_entry(cwd, name)?.is_some();
        let closed = state::find_entry(cwd, name)?
            .map(|e| e.end.is_some())
            .unwrap_or(false);
        if !known || closed {
            let _ = git.run(&["worktree", "remove", "--force", &path_str(&path)]);
            let _ = std::fs::remove_dir_all(&path);
            removed += 1;
        }
    }
    println!("prune: removed {removed} worktree(s)");
    Ok(())
}

fn path_str(p: &Path) -> String {
    p.display().to_string()
}

fn git_in(dir: &Path, args: &[&str]) -> Result<String> {
    let out = std::process::Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .context("cannot run git")?;
    if !out.status.success() {
        bail!("git {} failed", args.join(" "));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}
