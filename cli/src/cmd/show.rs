//! Committed-work inspection: `show` and `commits`.
//!
//! Both read git objects from the batch ledger's `base..end` range, never the
//! working tree, so readers cannot accidentally review the implementer's
//! in-flight edits.

use anyhow::{anyhow, bail, Result};
use std::path::Path;

use crate::git::Git;
use crate::schema::Schema;
use crate::state;
use crate::util::PLANNING_DIR;

pub struct ShowArgs<'a> {
    pub task: &'a str,
    pub stat: bool,
    pub files: bool,
    pub file: Option<&'a str>,
    pub at: &'a str,
    pub lines: Option<(usize, usize)>,
    pub all_files: bool,
    pub json: bool,
    pub brief: bool,
}

pub fn run_show(cwd: &Path, schema: &Schema, args: &ShowArgs<'_>) -> Result<()> {
    let entry = state::find_entry(cwd, args.task)?
        .ok_or_else(|| anyhow!("task {} not in STATE.json or STATE_ARCHIVE.json", args.task))?;
    let base = entry.base.clone().ok_or_else(|| {
        anyhow!(
            "task {} has no base (run batch-start/ensure first)",
            args.task
        )
    })?;
    let end = entry.end.clone();
    let git = Git::new(cwd);

    if let Some(path) = args.file {
        let commit = if args.at == "base" {
            Some(&base)
        } else {
            end.as_ref()
        };
        let commit = commit.ok_or_else(|| {
            anyhow!(
                "task {} has no {} commit (in progress?)",
                args.task,
                args.at
            )
        })?;
        let content = git.show_file(commit, path)?;
        match args.lines {
            Some((a, b)) => {
                let lines: Vec<&str> = content.lines().collect();
                if a == 0 || a > lines.len() {
                    bail!(
                        "line range {a}:{b} outside {} ({} lines)",
                        path,
                        lines.len()
                    );
                }
                let b = b.min(lines.len());
                if args.json {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&serde_json::json!({
                            "file": path,
                            "at": commit,
                            "lines": &lines[a - 1..b],
                        }))?
                    );
                } else {
                    for line in &lines[a - 1..b] {
                        println!("{line}");
                    }
                }
            }
            None => {
                if args.json {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&serde_json::json!({
                            "file": path,
                            "at": commit,
                            "content": content,
                        }))?
                    );
                } else {
                    print!("{content}");
                }
            }
        }
        return Ok(());
    }

    if args.brief {
        print_brief(cwd, &git, args, &base, end.as_deref())?;
        return Ok(());
    }

    let end = end.ok_or_else(|| {
        anyhow!(
            "task {} is in progress (end not set); nothing to show",
            args.task
        )
    })?;

    let excludes: &[String] = if args.all_files {
        &[]
    } else {
        &schema.show_exclude
    };

    if args.files {
        let files: Vec<serde_json::Value> = git
            .numstat(&base, &end, excludes)?
            .into_iter()
            .map(|(added, deleted, path)| {
                serde_json::json!({"added": added, "deleted": deleted, "path": path})
            })
            .collect();
        if args.json {
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({"files": files}))?
            );
        } else {
            for f in &files {
                println!(
                    "{}\t{}\t{}",
                    f["added"].as_str().unwrap_or(""),
                    f["deleted"].as_str().unwrap_or(""),
                    f["path"].as_str().unwrap_or("")
                );
            }
        }
        return Ok(());
    }

    let diff = git.diff(&base, &end, args.stat, excludes)?;
    if args.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "task": args.task,
                "base": base,
                "end": end,
                "diff": diff,
            }))?
        );
        return Ok(());
    }
    if diff.trim().is_empty() {
        if excludes.is_empty() {
            println!(
                "(no changes in {}..{} outside {PLANNING_DIR})",
                git.short(&base),
                git.short(&end)
            );
        } else {
            println!(
                "(no changes in {}..{} outside {PLANNING_DIR} and show_exclude)",
                git.short(&base),
                git.short(&end)
            );
        }
    } else {
        print!("{diff}");
    }
    Ok(())
}

/// Three-line summary of a batch: task + title, state + first Effect
/// sentence, and the `base..end` commit count.
///
/// Title/state/effect come from the ROADMAP row (archive included); a task
/// without a row still reports its ledger facts.
fn print_brief(
    cwd: &Path,
    git: &Git<'_>,
    args: &ShowArgs<'_>,
    base: &str,
    end: Option<&str>,
) -> Result<()> {
    let row = crate::cmd::list::task_row(cwd, args.task);
    let title = row
        .as_ref()
        .map(|r| r.title().to_string())
        .unwrap_or_else(|| "—".to_string());
    let state = row
        .as_ref()
        .map(|r| r.status().to_string())
        .unwrap_or_else(|| "—".to_string());
    let effect = row.map(|r| r.cells[4].clone()).unwrap_or_default();
    let commits = match end {
        Some(e) => git.log_oneline(base, e)?.lines().count(),
        None => 0,
    };
    let first = first_sentence(&effect);
    if args.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "task": args.task,
                "title": title,
                "state": state,
                "effect_first_sentence": first,
                "commits": commits,
            }))?
        );
        return Ok(());
    }
    println!("{}  {}", args.task, title);
    if first.is_empty() {
        println!("{state}");
    } else {
        println!("{state}  {first}");
    }
    match end {
        Some(e) => println!("{commits} commits in {}..{}", git.short(base), git.short(e)),
        None => println!("{commits} commits in {}..- (in progress)", git.short(base)),
    }
    Ok(())
}

/// The first sentence of an Effect cell: up to the first `。`, cut at 120
/// characters. An empty cell yields an empty string.
fn first_sentence(effect: &str) -> String {
    let head = effect.split('。').next().unwrap_or(effect).trim();
    crate::util::truncate_chars(head, 120)
}

pub fn run_commits(cwd: &Path, task: &str, json: bool) -> Result<()> {
    let entry = state::find_entry(cwd, task)?
        .ok_or_else(|| anyhow!("task {task} not in STATE.json or STATE_ARCHIVE.json"))?;
    let base = entry
        .base
        .as_deref()
        .ok_or_else(|| anyhow!("task {task} has no base"))?;
    let end = entry
        .end
        .as_deref()
        .ok_or_else(|| anyhow!("task {task} is in progress (end not set)"))?;
    let git = Git::new(cwd);
    let log = git.log_oneline(base, end)?;
    if json {
        let commits: Vec<serde_json::Value> = log
            .lines()
            .filter_map(|line| {
                line.split_once(' ')
                    .map(|(hash, subject)| serde_json::json!({"hash": hash, "subject": subject}))
            })
            .collect();
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "task": task,
                "base": base,
                "end": end,
                "commits": commits,
            }))?
        );
        return Ok(());
    }
    if log.trim().is_empty() {
        println!("(no commits in {}..{})", git.short(base), git.short(end));
    } else {
        print!("{log}");
    }
    Ok(())
}
