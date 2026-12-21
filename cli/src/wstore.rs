//! The nested git repo inside `.w1mer/`: the archive's recovery device.
//!
//! `init` turns `.w1mer/` into its own git repository — no push, no hooks, no
//! branches, no review — and every mutating command commits the archive paths
//! it wrote, so a lost or corrupted working copy can be recovered from this
//! repo alone. Path-scoped commits keep unrelated uncommitted archive files
//! out of every mutation's commit; only `init`/adoption deliberately captures
//! the whole tree as the repository's baseline. Everything here is
//! best-effort: a git failure warns on stderr and never fails the command that
//! triggered it.

use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf};
use std::process::Command;

use crate::util::PLANNING_DIR;

/// The nested repo's ignore list: snapshot worktrees are gitlinks that churn
/// on every rebuild, lock files are ephemeral, archives and temp files never
/// belong in the history.
const GITIGNORE: &str = "\
# snapshots/ holds git worktrees of the outer project (gitlinks churn).
snapshots/
# .lock is the advisory lock held while a command mutates the archive.
.lock
*.tar.zst
*.tmp
";

fn root(cwd: &Path) -> PathBuf {
    cwd.join(PLANNING_DIR)
}

/// Run git inside a directory; `None` on any failure (the caller decides
/// whether that is fatal — here nothing is).
fn git<S: AsRef<OsStr>>(dir: &Path, args: &[S]) -> Option<String> {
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
///
/// Unlike the path-scoped commits after mutations, this whole-tree capture is
/// intended: creating the recovery repo must snapshot every file already in
/// `.w1mer/`, and adopting an existing repo with uncommitted state must
/// swallow that state as the migration baseline.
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

/// Best-effort commit of only the given `.w1mer/` paths. Each path may be
/// absolute, project-relative (`.w1mer/...`), or archive-relative
/// (`tasks/01/task.toml`); a directory pathspec covers every change beneath
/// it. `git add -A -- <paths>` records additions, modifications and deletions
/// inside those paths while leaving unrelated dirty files untouched. Silently
/// skips when the archive is not a repo, no path matched, or nothing staged;
/// a git failure warns and never propagates to the caller.
pub fn commit_paths<P: AsRef<Path>>(cwd: &Path, message: &str, paths: &[P]) {
    if !is_repo(cwd) {
        return;
    }
    let dir = root(cwd);
    let mut specs: Vec<String> = Vec::new();
    for path in paths {
        if let Some(rel) = archive_rel(cwd, path.as_ref()) {
            if !specs.contains(&rel) {
                specs.push(rel);
            }
        }
    }
    let specs = stageable_specs(&dir, specs);
    if specs.is_empty() {
        return;
    }
    ensure_identity(&dir);
    let mut args: Vec<String> = Vec::with_capacity(specs.len() + 3);
    args.push("add".into());
    args.push("-A".into());
    args.push("--".into());
    args.extend(specs);
    if git(&dir, &args).is_none() {
        warn("git add failed; state stays uncommitted".into());
        return;
    }
    commit_staged(&dir, message);
}

/// Normalize one caller path to a `.w1mer/`-relative slash-separated
/// pathspec, or `None` when it points outside the archive.
fn archive_rel(cwd: &Path, path: &Path) -> Option<String> {
    let rel = if path.is_absolute() {
        if let Ok(p) = path.strip_prefix(root(cwd)) {
            p.to_path_buf()
        } else if let Ok(p) = path.strip_prefix(cwd) {
            p.strip_prefix(PLANNING_DIR).ok()?.to_path_buf()
        } else {
            return None;
        }
    } else {
        let clean: PathBuf = path
            .components()
            .filter(|c| !matches!(c, Component::CurDir))
            .collect();
        clean
            .strip_prefix(PLANNING_DIR)
            .map(Path::to_path_buf)
            .unwrap_or(clean)
    };
    let s = rel.to_string_lossy().replace('\\', "/");
    let s = s.trim_matches('/').to_string();
    if s.is_empty() || s.split('/').any(|c| c.is_empty() || c == "." || c == "..") {
        return None;
    }
    Some(s)
}

/// Drop pathspecs that match neither a worktree entry nor a tracked index
/// entry: `git add` fails the whole call when any pathspec matches nothing,
/// and commands often pass optional targets that were not written this run.
/// Missing paths that still have tracked entries (a moved/deleted file or
/// directory) stay in the list so `git add -A` records the deletion.
fn stageable_specs(dir: &Path, specs: Vec<String>) -> Vec<String> {
    let mut out = Vec::new();
    let mut missing = Vec::new();
    for spec in specs {
        if dir.join(&spec).exists() {
            out.push(spec);
        } else {
            missing.push(spec);
        }
    }
    if missing.is_empty() {
        return out;
    }
    let mut args: Vec<String> = vec![
        "ls-files".into(),
        "--cached".into(),
        "-z".into(),
        "--".into(),
    ];
    args.extend(missing.iter().cloned());
    let tracked = git(dir, &args).unwrap_or_default();
    let entries: Vec<&str> = tracked.split('\0').filter(|s| !s.is_empty()).collect();
    for spec in missing {
        let prefix = format!("{spec}/");
        if entries
            .iter()
            .any(|entry| *entry == spec || entry.starts_with(&prefix))
        {
            out.push(spec);
        }
    }
    out
}

fn dirty(dir: &Path) -> bool {
    git(dir, &["status", "--porcelain"])
        .map(|s| !s.is_empty())
        .unwrap_or(false)
}

fn has_staged(dir: &Path) -> bool {
    git(dir, &["diff", "--cached", "--name-only"])
        .map(|s| !s.is_empty())
        .unwrap_or(false)
}

/// Stage everything and commit when something is actually staged. Under
/// parallel writers the fs2 lock serialises callers, but a stray `index.lock`
/// still degrades to a warning: the next successful commit carries the state.
/// Only `ensure_repo` uses this whole-tree capture; mutations go through
/// [`commit_paths`].
fn capture(cwd: &Path, message: &str) {
    let dir = root(cwd);
    ensure_identity(&dir);
    if git(&dir, &["add", "-A"]).is_none() {
        warn("git add failed; state stays uncommitted".into());
        return;
    }
    commit_staged(&dir, message);
}

fn commit_staged(dir: &Path, message: &str) {
    if !has_staged(dir) {
        return;
    }
    if git(dir, &["commit", "--quiet", "-m", message]).is_none() {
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
        commit_paths(tmp.path(), "build: regen 0 indexes", &["ROADMAP.md"]);
        assert_eq!(git(&dir, &["rev-list", "--count", "HEAD"]).unwrap(), count);
        // A real change lands with the given message.
        std::fs::write(dir.join("ROADMAP.md"), "changed\n").unwrap();
        commit_paths(tmp.path(), "set: 01 todo→done", &["ROADMAP.md"]);
        let log = git(&dir, &["log", "--format=%s", "-1"]).unwrap();
        assert_eq!(log, "set: 01 todo→done");
        // Without a repo the call is a silent no-op.
        let plain = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(plain.path().join(".w1mer")).unwrap();
        commit_paths(plain.path(), "noop", &["ROADMAP.md"]);
        assert!(!plain.path().join(".w1mer/.git").exists());
    }

    #[test]
    fn commit_paths_leaves_unrelated_dirty_files_out() {
        let tmp = tempfile::tempdir().unwrap();
        crate::cmd::init::run(tmp.path()).unwrap();
        let cwd = tmp.path();
        let dir = cwd.join(".w1mer");
        std::fs::write(dir.join("ROADMAP.md"), "kept dirty\n").unwrap();
        std::fs::write(dir.join("CHANGES.md"), "target\n").unwrap();
        commit_paths(cwd, "delta: own file", &["CHANGES.md"]);
        let committed = git(&dir, &["show", "--name-only", "--format=", "HEAD"]).unwrap();
        assert_eq!(committed, "CHANGES.md", "{committed}");
        let status = git(&dir, &["status", "--porcelain"]).unwrap();
        assert!(status.contains("ROADMAP.md"), "{status}");
        assert!(!status.contains("CHANGES.md"), "{status}");
        // Paths from the project root or absolute paths normalize the same.
        std::fs::write(dir.join("ROADMAP.md"), "project path\n").unwrap();
        commit_paths(cwd, "set: path form", &[cwd.join(".w1mer/ROADMAP.md")]);
        let committed = git(&dir, &["show", "--name-only", "--format=", "HEAD"]).unwrap();
        assert_eq!(committed, "ROADMAP.md", "{committed}");
    }

    #[test]
    fn commit_paths_captures_deletions_and_skips_absent_optional_paths() {
        let tmp = tempfile::tempdir().unwrap();
        crate::cmd::init::run(tmp.path()).unwrap();
        let cwd = tmp.path();
        let dir = cwd.join(".w1mer");
        std::fs::write(dir.join("old.md"), "gone\n").unwrap();
        commit_paths(cwd, "test: add old", &["old.md"]);
        std::fs::remove_file(dir.join("old.md")).unwrap();
        // An optional path that does not exist and is not tracked is skipped.
        commit_paths(cwd, "test: delete old", &["old.md", "never-written.md"]);
        let log = git(&dir, &["log", "--format=%s", "-1"]).unwrap();
        assert_eq!(log, "test: delete old");
        let status = git(&dir, &["status", "--porcelain"]).unwrap();
        assert!(!status.contains("old.md"), "{status}");
        assert!(!dir.join("old.md").exists());
    }

    #[test]
    fn commit_paths_accepts_project_relative_and_directory_paths() {
        let tmp = tempfile::tempdir().unwrap();
        crate::cmd::init::run(tmp.path()).unwrap();
        let cwd = tmp.path();
        let dir = cwd.join(".w1mer");
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("sub/a.txt"), "a\n").unwrap();
        commit_paths(cwd, "test: add sub dir", &[".w1mer/sub"]);
        let committed = git(&dir, &["show", "--name-only", "--format=", "HEAD"]).unwrap();
        assert_eq!(committed, "sub/a.txt", "{committed}");
        // A source directory moved away still commits its removal.
        std::fs::rename(dir.join("sub"), dir.join("moved")).unwrap();
        commit_paths(cwd, "test: move sub", &["sub", "moved"]);
        let status = git(&dir, &["status", "--porcelain"]).unwrap();
        assert!(!status.contains("sub/a.txt"), "{status}");
        assert!(!status.contains("moved/a.txt"), "{status}");
    }
}
