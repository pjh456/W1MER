//! Thin wrapper over the system `git` binary.
//!
//! Deliberately not `git2`: no C toolchain, trivial cross-compilation, and the
//! system git is always the same version the agents already use.

use anyhow::{bail, Context, Result};
use std::path::Path;
use std::process::Command;

pub struct Git<'a> {
    cwd: &'a Path,
}

impl<'a> Git<'a> {
    pub fn new(cwd: &'a Path) -> Self {
        Git { cwd }
    }

    fn output(&self, args: &[&str]) -> Result<std::process::Output> {
        Command::new("git")
            .args(args)
            .current_dir(self.cwd)
            .output()
            .context("cannot run git (is it on PATH?)")
    }

    pub fn run(&self, args: &[&str]) -> Result<String> {
        let out = self.output(args)?;
        if !out.status.success() {
            bail!(
                "git {} failed: {}",
                args.join(" "),
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        Ok(String::from_utf8_lossy(&out.stdout).to_string())
    }

    pub fn head(&self) -> Result<String> {
        Ok(self.run(&["rev-parse", "HEAD"])?.trim().to_string())
    }

    /// Changed paths in the working tree, excluding `ignore` pathspecs.
    pub fn dirty(&self, exclude: &[&str]) -> Result<Vec<String>> {
        let mut args = vec!["status", "--porcelain", "--untracked-files=all", "--", "."];
        for e in exclude {
            args.push(e);
        }
        let text = self.run(&args)?;
        Ok(text
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| l.to_string())
            .collect())
    }

    pub fn diff(&self, base: &str, end: &str, stat: bool) -> Result<String> {
        let range = format!("{base}..{end}");
        let mut args = vec!["diff"];
        if stat {
            args.push("--stat");
        }
        args.push(&range);
        args.push("--");
        args.push(".");
        args.push(":(exclude).w1mer");
        self.run(&args)
    }

    /// `(added, deleted, path)` per changed file.
    pub fn numstat(&self, base: &str, end: &str) -> Result<Vec<(String, String, String)>> {
        let range = format!("{base}..{end}");
        let text = self.run(&["diff", "--numstat", &range, "--", ".", ":(exclude).w1mer"])?;
        let mut out = Vec::new();
        for line in text.lines() {
            let mut it = line.splitn(3, '\t');
            if let (Some(a), Some(d), Some(p)) = (it.next(), it.next(), it.next()) {
                out.push((a.to_string(), d.to_string(), p.to_string()));
            }
        }
        Ok(out)
    }

    /// File content at a commit, never the working tree.
    pub fn show_file(&self, commit: &str, path: &str) -> Result<String> {
        self.run(&["show", &format!("{commit}:{path}")])
    }

    pub fn log_oneline(&self, base: &str, end: &str) -> Result<String> {
        self.run(&["log", "--oneline", &format!("{base}..{end}")])
    }

    pub fn short(&self, commit: &str) -> String {
        commit.chars().take(7).collect()
    }
}
