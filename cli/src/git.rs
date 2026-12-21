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

    pub fn run(&self, args: &[&str]) -> Result<String> {
        let out = Command::new("git")
            .args(args)
            .current_dir(self.cwd)
            .output()
            .context("cannot run git (is it on PATH?)")?;
        if !out.status.success() {
            bail!(
                "git {} failed: {}",
                args.join(" "),
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        Ok(String::from_utf8_lossy(&out.stdout).to_string())
    }

    pub(crate) fn run_owned(&self, args: &[String]) -> Result<String> {
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        self.run(&refs)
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

    pub fn diff(&self, base: &str, end: &str, stat: bool, excludes: &[String]) -> Result<String> {
        let mut args: Vec<String> = vec!["diff".into()];
        if stat {
            args.push("--stat".into());
        }
        args.push(format!("{base}..{end}"));
        args.push("--".into());
        args.push(".".into());
        args.push(":(exclude).w1mer".into());
        args.extend(crate::util::exclude_pathspecs(excludes));
        self.run_owned(&args)
    }

    /// `(added, deleted, path)` per changed file.
    pub fn numstat(
        &self,
        base: &str,
        end: &str,
        excludes: &[String],
    ) -> Result<Vec<(String, String, String)>> {
        let mut args: Vec<String> = vec![
            "diff".into(),
            "--numstat".into(),
            format!("{base}..{end}"),
            "--".into(),
            ".".into(),
            ":(exclude).w1mer".into(),
        ];
        args.extend(crate::util::exclude_pathspecs(excludes));
        let text = self.run_owned(&args)?;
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
