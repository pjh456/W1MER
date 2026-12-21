//! Architecture-impact deltas and the dynamic codebase layer.
//!
//! Reviewers append tagged deltas during a batch; `sync` folds them into the
//! per-module docs and clears the changelog. Kept separate from the archive
//! series so the stable/dynamic layers have one owner each.

use anyhow::{bail, Context, Result};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::frontmatter;
use crate::git::Git;
use crate::schema::Schema;
use crate::util::{today_iso, write_atomic, PLANNING_DIR};
use crate::wstore;

/// The delta log path: `.w1mer/CHANGES.md` since the series retirement,
/// with the legacy `detail/CHANGES.md` as fallback for unmigrated archives.
pub(crate) fn changes_path(root: &Path) -> PathBuf {
    let moved = root.join("CHANGES.md");
    if moved.exists() {
        return moved;
    }
    root.join("detail").join("CHANGES.md")
}

pub fn run_sync(cwd: &Path, schema: &Schema, apply: bool, json: bool) -> Result<()> {
    let _ = schema;
    let root = cwd.join(PLANNING_DIR);
    let changes = changes_path(&root);
    if !changes.exists() {
        bail!(".w1mer/CHANGES.md missing (run 'w1mer init')");
    }
    let _guard = crate::state::lock(cwd)?;
    let (meta, body) = frontmatter::read(&changes)?;
    let deltas = parse_deltas(&body);
    if deltas.is_empty() {
        if json {
            println!(
                "{}",
                serde_json::to_string_pretty(
                    &serde_json::json!({"modules": {}, "unassigned": []})
                )?
            );
        } else {
            println!("no deltas in CHANGES.md");
        }
        return Ok(());
    }
    let modules = codebase_modules(cwd);
    let mut tagged: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut unassigned = Vec::new();
    for d in &deltas {
        let cap = delta_tag_re().captures(d);
        match cap {
            Some(c) if modules.contains(&c[1].to_string()) => {
                tagged
                    .entry(c[1].to_string())
                    .or_default()
                    .push(c[2].to_string());
            }
            _ => unassigned.push(d.clone()),
        }
    }
    if !apply {
        if json {
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "modules": tagged,
                    "unassigned": unassigned,
                }))?
            );
            return Ok(());
        }
        for m in &modules {
            if let Some(items) = tagged.get(m) {
                println!("-> {m}.md");
                for t in items {
                    println!("    {t}");
                }
            }
        }
        if !unassigned.is_empty() {
            println!("-> unassigned");
            for t in &unassigned {
                println!("    {t}");
            }
        }
        println!("(dry run; use --apply to write)");
        return Ok(());
    }
    let today = today_iso();
    let git = Git::new(cwd);
    let stamp = git
        .head()
        .map(|h| git.short(&h))
        .unwrap_or_else(|_| today.clone());
    // Pre-flight every module before touching the disk: a missing file must
    // abort the whole sync, not leave half the modules compacted while
    // CHANGES.md still holds the deltas.
    let mut prepared: Vec<(String, std::path::PathBuf, String, usize)> = Vec::new();
    for m in &modules {
        let Some(items) = tagged.get(m) else { continue };
        let path = root.join("codebase").join(format!("{m}.md"));
        if !path.exists() {
            bail!("{} missing", path.display());
        }
        let text = std::fs::read_to_string(&path)
            .with_context(|| format!("cannot read {}", path.display()))?;
        let block: Vec<String> = items.iter().map(|t| format!("- {t}")).collect();
        let text = append_compact(&text, &today, &block);
        prepared.push((m.clone(), path, text, items.len()));
    }

    let mut applied: BTreeMap<String, usize> = BTreeMap::new();
    let mut touched: Vec<PathBuf> = Vec::new();
    for (m, path, text, n) in &prepared {
        write_atomic(path, text)?;
        touched.push(path.clone());
        applied.insert(m.clone(), *n);
        if !json {
            println!("updated {m}.md  (+{n} deltas)");
        }
    }
    update_last_sync(cwd, &modules, &stamp)?;
    touched.push(root.join("codebase").join("INDEX.md"));
    let cleared = clear_deltas(&body);
    frontmatter::write(&changes, &meta, &cleared)?;
    touched.push(changes.clone());
    wstore::commit_paths(
        cwd,
        &format!("sync: compact {} deltas", deltas.len()),
        &touched,
    );
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "applied": applied,
                "cleared": true,
                "last_sync": stamp,
            }))?
        );
    } else {
        println!("cleared CHANGES.md");
        println!("codebase/INDEX.md last_sync -> {stamp}");
    }
    Ok(())
}

/// Append a compact block. Blocks are preserved until a mapper or maintainer
/// folds them into the module prose; silently dropping history here would lose
/// architecture notes that `sync --apply` never merged.
fn append_compact(text: &str, date: &str, block: &[String]) -> String {
    format!(
        "{}\n\n## Compact {date}\n\n{}\n",
        text.trim_end(),
        block.join("\n")
    )
}

/// Refresh the `last_sync` cell for the modules just compacted.
fn update_last_sync(cwd: &Path, modules: &[String], stamp: &str) -> Result<()> {
    let path = cwd.join(PLANNING_DIR).join("codebase").join("INDEX.md");
    let Ok(text) = std::fs::read_to_string(&path) else {
        return Ok(());
    };
    let mut out = Vec::new();
    for line in text.lines() {
        let t = line.trim();
        if t.starts_with('|') && t.ends_with('|') {
            let mut cells: Vec<&str> = t[1..t.len() - 1].split('|').map(str::trim).collect();
            if cells.len() >= 4
                && cells[0] != "module"
                && !cells[0].chars().all(|c| c == '-')
                && modules.iter().any(|m| m == cells[0])
            {
                cells[2] = stamp;
                out.push(format!("| {} |", cells.join(" | ")));
                continue;
            }
        }
        out.push(line.to_string());
    }
    let mut rendered = out.join("\n");
    if text.ends_with('\n') && !rendered.ends_with('\n') {
        rendered.push('\n');
    }
    write_atomic(&path, &rendered)?;
    Ok(())
}

fn delta_tag_re() -> &'static regex::Regex {
    static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    RE.get_or_init(|| regex::Regex::new(r"^\[([A-Za-z0-9_.-]+)\]\s*(.*)$").unwrap())
}

/// Append one architecture-impact delta for the reviewer.
///
/// The CHANGES.md contract is easy to get wrong by hand (tag syntax, section
/// placement, the `(empty)` placeholder); this makes the only correct form a
/// single command.
pub fn run_delta(cwd: &Path, schema: &Schema, module: Option<&str>, text: &str) -> Result<()> {
    let _ = schema;
    let root = cwd.join(PLANNING_DIR);
    let path = changes_path(&root);
    if !path.exists() {
        bail!(".w1mer/CHANGES.md missing (run 'w1mer init')");
    }
    let _guard = crate::state::lock(cwd)?;
    let (meta, body) = frontmatter::read(&path)?;
    if text.contains('\n') {
        bail!("a delta is one line; pass one bullet per call");
    }
    let bullet = match module {
        Some(m) => format!("[{m}] {}", text.trim()),
        None => text.trim().to_string(),
    };
    if parse_deltas(&body).iter().any(|d| d == &bullet) {
        println!("delta already present");
        return Ok(());
    }
    if let Some(m) = module {
        let known = codebase_modules(cwd);
        if !known.is_empty() && !known.iter().any(|k| k == m) {
            bail!(
                "unknown module '{m}' (codebase/INDEX.md has: {})",
                known.join(", ")
            );
        }
    }
    let new_body = append_delta(&body, &format!("- {bullet}"));
    frontmatter::write(&path, &meta, &new_body)?;
    println!("recorded delta: - {bullet}");
    wstore::commit_paths(
        cwd,
        &format!("delta: {}", module.unwrap_or("unassigned")),
        &[path],
    );
    Ok(())
}

fn append_delta(body: &str, line: &str) -> String {
    let Some(pos) = body.find("## Deltas") else {
        let mut out = body.trim_end().to_string();
        out.push_str("\n\n## Deltas\n\n");
        out.push_str(line);
        out.push('\n');
        return out;
    };
    let after = pos + "## Deltas".len();
    let end = body[after..]
        .find("\n## ")
        .map(|i| after + i)
        .unwrap_or(body.len());
    let mut lines: Vec<String> = body[after..end].lines().map(str::to_string).collect();
    lines.retain(|l| l.trim() != "- (empty)");
    match lines.iter().rposition(|l| l.trim_start().starts_with("- ")) {
        Some(i) => lines.insert(i + 1, line.to_string()),
        None => {
            if lines.last().map(|l| !l.trim().is_empty()).unwrap_or(false) {
                lines.push(String::new());
            }
            lines.push(line.to_string());
        }
    }
    let mut out = String::new();
    out.push_str(&body[..after]);
    out.push_str(&lines.join("\n"));
    out.push_str(&body[end..]);
    if !out.ends_with('\n') {
        out.push('\n');
    }
    out
}

/// Bullets under `## Deltas`, ignoring blockquote guidance lines.
pub fn parse_deltas(body: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut inside = false;
    for line in body.lines() {
        if line.trim() == "## Deltas" {
            inside = true;
            continue;
        }
        if inside {
            if line.trim_start().starts_with("## ") {
                break;
            }
            let t = line.trim();
            if let Some(item) = t.strip_prefix("- ") {
                let item = item.trim();
                if !item.is_empty() && item != "(empty)" {
                    out.push(item.to_string());
                }
            }
        }
    }
    out
}

/// Replace the `## Deltas` bullet list with `- (empty)`, preserving comments.
pub fn clear_deltas(body: &str) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut inside = false;
    let mut cleared = false;
    for line in body.lines() {
        if line.trim() == "## Deltas" {
            inside = true;
            out.push(line.to_string());
            continue;
        }
        if inside {
            if line.trim_start().starts_with("## ") {
                if !cleared {
                    out.push(String::new());
                    out.push("- (empty)".into());
                    out.push(String::new());
                    cleared = true;
                }
                inside = false;
                out.push(line.to_string());
                continue;
            }
            if line.trim_start().starts_with("- ") {
                if !cleared {
                    out.push(String::new());
                    out.push("- (empty)".into());
                    cleared = true;
                }
                continue;
            }
            // Keep blockquote guidance and blank lines before the first bullet.
            if !cleared {
                out.push(line.to_string());
            }
            continue;
        }
        out.push(line.to_string());
    }
    if inside && !cleared {
        out.push(String::new());
        out.push("- (empty)".into());
    }
    let mut text = out.join("\n");
    if body.ends_with('\n') && !text.ends_with('\n') {
        text.push('\n');
    }
    text
}

pub fn codebase_modules(cwd: &Path) -> Vec<String> {
    let idx = cwd.join(PLANNING_DIR).join("codebase").join("INDEX.md");
    let Ok(text) = std::fs::read_to_string(idx) else {
        return Vec::new();
    };
    let mut mods = Vec::new();
    for line in text.lines() {
        let t = line.trim();
        if !t.starts_with('|') || !t.ends_with('|') {
            continue;
        }
        let cells: Vec<&str> = t[1..t.len() - 1].split('|').map(str::trim).collect();
        if cells.len() < 2 || cells[0] == "module" || cells[0].chars().all(|c| c == '-') {
            continue;
        }
        mods.push(cells[0].to_string());
    }
    mods
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deltas_parse_and_clear() {
        let body = "# Recent Changes\n\n## Deltas\n\n> guidance\n\n- [gc] one\n- [vm] two\n- untagged\n\n## Other\n\nkeep\n";
        let d = parse_deltas(body);
        assert_eq!(d.len(), 3);
        let cleared = clear_deltas(body);
        assert!(cleared.contains("- (empty)"));
        assert!(!cleared.contains("[gc] one"));
        assert!(cleared.contains("## Other"));
        assert!(cleared.contains("keep"));
        assert!(parse_deltas(&cleared).is_empty());
    }

    #[test]
    fn delta_appends_and_dedupes() {
        let body = "# Changes\n\n## Deltas\n\n> guidance\n\n- (empty)\n\n## Notes\n\nkeep\n";
        let one = append_delta(body, "- [gc] moved");
        let two = append_delta(&one, "- [vm] also");
        assert!(two.contains("- [gc] moved"));
        assert!(two.contains("- [vm] also"));
        assert!(!two.contains("- (empty)"));
        assert!(two.trim_end().ends_with("keep"));
        assert_eq!(parse_deltas(&two).len(), 2);
    }

    #[test]
    fn append_compact_preserves_all_blocks() {
        let mut text = String::from("# module\n");
        for i in 0..8 {
            text = append_compact(&text, "2026-01-01", &[format!("- old {i}")]);
        }
        assert_eq!(text.matches("## Compact ").count(), 8);
        assert!(text.contains("- old 0"));
        assert!(text.contains("- old 7"));
    }
}
