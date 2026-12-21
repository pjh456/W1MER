//! The nested git repo inside `.w1mer/`: the archive's recovery device.
//!
//! `init` turns `.w1mer/` into its own git repository — no push, no hooks,
//! no branches, no review — and every mutating command commits the whole
//! archive after writing, so a lost or corrupted working copy can be
//! recovered from this repo alone. Everything here is best-effort: a git
//! failure warns on stderr and never fails the command that triggered it.

use std::path::{Path, PathBuf};
use std::process::Command;

use crate::util::PLANNING_DIR;

/// The nested repo's ignore list: snapshot worktrees are gitlinks that churn
/// on every rebuild, archives and temp files never belong in the history.
const GITIGNORE: &str = "\
# snapshots/ holds git worktrees of the outer project (gitlinks churn).
snapshots/
*.tar.zst
*.tmp
";

fn root(cwd: &Path) -> PathBuf {
    cwd.join(PLANNING_DIR)
}

/// Run git inside a directory; `None` on any failure (the caller decides
/// whether that is fatal — here nothing is).
fn git(dir: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn warn(msg: String) {
    eprintln!("warning: .w1mer git: {msg}");
}

fn is_repo(cwd: &Path) -> bool {
    root(cwd).join(".git").exists()
}

/// Idempotent repo setup for `init`: `git init` only when missing, the
/// ignore list and the fallback identity only when absent, and a capture of
/// the current state as the initial commit (or of a dirty tree when the repo
/// already has history). `message` names the capture.
pub fn ensure_repo(cwd: &Path, message: &str) {
    let dir = root(cwd);
    if !dir.join(".git").exists() && git(&dir, &["init", "--quiet"]).is_none() {
        warn("git init failed; the archive stays unversioned".into());
        return;
    }
    let ignore = dir.join(".gitignore");
    if !ignore.exists() {
        let _ = std::fs::write(&ignore, GITIGNORE);
    }
    ensure_identity(&dir);
    // A repo without history captures everything as its initial commit; a
    // repo with history only needs to swallow an uncommitted working state
    // (the migration case: an existing repo with dirty files).
    if git(&dir, &["rev-parse", "HEAD"]).is_none() {
        capture(cwd, message);
    } else if dirty(&dir) {
        capture(cwd, "init: capture uncommitted state");
    }
}

/// Best-effort commit of every `.w1mer/` change since the last commit.
/// Silently skips when the archive is not a repo or nothing changed; a git
/// failure warns and never propagates to the caller.
pub fn commit(cwd: &Path, message: &str) {
    if !is_repo(cwd) {
        return;
    }
    capture(cwd, message);
}

fn dirty(dir: &Path) -> bool {
    git(dir, &["status", "--porcelain"])
        .map(|s| !s.is_empty())
        .unwrap_or(false)
}

/// Stage everything and commit when something is actually staged. Under
/// parallel writers the fs2 lock serialises callers, but a stray `index.lock`
/// still degrades to a warning: the next successful commit carries the state.
fn capture(cwd: &Path, message: &str) {
    let dir = root(cwd);
    ensure_identity(&dir);
    if git(&dir, &["add", "-A"]).is_none() {
        warn("git add failed; state stays uncommitted".into());
        return;
    }
    if !dirty(&dir) {
        return;
    }
    if git(&dir, &["commit", "--quiet", "-m", message]).is_none() {
        warn(format!("git commit failed: {message}"));
    }
}

/// Inherit the global git identity; fall back to a repo-local one so the
/// initial commit never fails on a machine without a configured identity.
fn ensure_identity(dir: &Path) {
    let has_email = git(dir, &["config", "user.email"])
        .map(|v| !v.is_empty())
        .unwrap_or(false);
    if !has_email {
        let _ = git(dir, &["config", "user.name", "w1mer"]);
        let _ = git(dir, &["config", "user.email", "w1mer@local"]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn init_creates_a_repo_and_commits_the_scaffold() {
        let tmp = tempfile::tempdir().unwrap();
        crate::cmd::init::run(tmp.path()).unwrap();
        let dir = tmp.path().join(".w1mer");
        assert!(dir.join(".git").exists(), "no nested repo");
        assert!(dir.join(".gitignore").exists());
        let log = git(&dir, &["log", "--format=%s"]).unwrap();
        assert!(log.contains("init: scaffold planning state"), "{log}");
        // The scaffold is committed: the tree is clean afterwards.
        assert!(!dirty(&dir));
    }

    #[test]
    fn repeated_init_is_idempotent() {
        let tmp = tempfile::tempdir().unwrap();
        crate::cmd::init::run(tmp.path()).unwrap();
        let dir = tmp.path().join(".w1mer");
        let first = git(&dir, &["rev-list", "--count", "HEAD"]).unwrap();
        // A clean tree: the second init adds no commit and rewrites nothing.
        crate::cmd::init::run(tmp.path()).unwrap();
        assert_eq!(git(&dir, &["rev-list", "--count", "HEAD"]).unwrap(), first);
        // An existing non-empty archive takes the adoption path without
        // failing: the repo swallows the new state as one capture commit.
        std::fs::write(dir.join("ROADMAP.md"), "# adopted\n").unwrap();
        crate::cmd::init::run(tmp.path()).unwrap();
        let log = git(&dir, &["log", "--format=%s"]).unwrap();
        assert!(log.contains("init: capture uncommitted state"), "{log}");
        assert!(!dirty(&dir));
    }

    #[test]
    fn commit_skips_clean_trees_and_warns_never_fails() {
        let tmp = tempfile::tempdir().unwrap();
        crate::cmd::init::run(tmp.path()).unwrap();
        let dir = tmp.path().join(".w1mer");
        let count = git(&dir, &["rev-list", "--count", "HEAD"]).unwrap();
        // No change: no new commit, no error.
        commit(tmp.path(), "build: regen 0 indexes");
        assert_eq!(git(&dir, &["rev-list", "--count", "HEAD"]).unwrap(), count);
        // A real change lands with the given message.
        std::fs::write(dir.join("ROADMAP.md"), "changed\n").unwrap();
        commit(tmp.path(), "set: 01 todo→done");
        let log = git(&dir, &["log", "--format=%s", "-1"]).unwrap();
        assert_eq!(log, "set: 01 todo→done");
        // Without a repo the call is a silent no-op.
        let plain = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(plain.path().join(".w1mer")).unwrap();
        commit(plain.path(), "noop");
        assert!(!plain.path().join(".w1mer/.git").exists());
    }
}
