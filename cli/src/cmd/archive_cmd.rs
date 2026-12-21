//! `w1mer archive`: keep the working set small.
//!
//! `ROADMAP.md` and `STATE.json` otherwise grow without bound (OxideJS reached
//! 415 KB / 197 KB), and every `list`, `re-rank` or `status` call pays for it.
//! Closed parent trees move to `ROADMAP_ARCHIVE.md`; old ledger entries move to
//! `STATE_ARCHIVE.json`. Ids are never reused, so the next-id scan reads the
//! archive too.

use anyhow::{bail, Result};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use crate::schema::Schema;
use crate::state;
use crate::util::{now_iso, write_atomic, PLANNING_DIR};
use crate::wstore;

pub struct ArchiveArgs {
    pub keep_recent: usize,
    pub dry_run: bool,
}

pub fn archive_path(cwd: &Path) -> std::path::PathBuf {
    cwd.join(PLANNING_DIR).join("ROADMAP_ARCHIVE.md")
}

pub fn state_archive_path(cwd: &Path) -> std::path::PathBuf {
    cwd.join(PLANNING_DIR).join("STATE_ARCHIVE.json")
}

pub fn run(cwd: &Path, schema: &Schema, args: &ArchiveArgs) -> Result<()> {
    let road = cwd.join(PLANNING_DIR).join("ROADMAP.md");
    if !road.exists() {
        bail!(".w1mer/ROADMAP.md missing (run 'w1mer init')");
    }
    // Hold the lock across the whole read-modify-write: a concurrent
    // `new task` / `set task` must not be overwritten by the archive rewrite.
    let _guard = state::lock(cwd)?;
    // Normalize here too: the rewrite below is line-oriented, and Windows
    // roadmaps otherwise leave stray `\r` in the kept text.
    let text = std::fs::read_to_string(&road)?.replace("\r\n", "\n");
    let rows = crate::roadmap::all_rows(&text);
    let task = schema.types.get("task");
    let open_states = task.map(|t| t.open_states.as_slice()).unwrap_or(&[]);
    let open: BTreeSet<String> = rows
        .iter()
        .filter(|r| r.is_open_in(open_states))
        .map(|r| r.id.clone())
        .collect();

    let archivable: BTreeSet<String> = rows
        .iter()
        .filter(|r| match task {
            Some(t) => t.is_closed_state(r.status()),
            None => matches!(r.status(), "done" | "reviewed"),
        })
        .filter(|r| {
            let prefix = format!("{}.", r.id);
            !open.iter().any(|id| id.starts_with(&prefix))
        })
        .map(|r| r.id.clone())
        .collect();

    // Split rows out of the roadmap, grouped by their section marker.
    let mut buckets: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut kept: Vec<String> = Vec::new();
    let mut section = String::new();
    for line in text.split('\n') {
        if let Some(name) = crate::roadmap::section_marker(line) {
            section = name.to_string();
        }
        if let Some((id, _, _)) = crate::roadmap::parse_row(line) {
            if archivable.contains(&id) {
                buckets
                    .entry(section.clone())
                    .or_default()
                    .push(line.to_string());
                continue;
            }
        }
        kept.push(line.to_string());
    }
    let mut new_road = kept.join("\n");
    if !new_road.ends_with('\n') {
        new_road.push('\n');
    }

    let mut archive_text = std::fs::read_to_string(archive_path(cwd)).unwrap_or_else(|_| {
        "# Roadmap archive\n\n> Closed task trees moved out of `ROADMAP.md`.\n\
         > Read-only: follow-ups get new ids, archived rows are never re-opened.\n"
            .to_string()
    });
    for (section, rows) in &buckets {
        archive_text = append_rows(&archive_text, section, rows);
    }

    let archived_rows: usize = buckets.values().map(|v| v.len()).sum();

    // Ledger: keep the most recently ended N closed entries in STATE.json.
    let mut st = state::load(cwd)?;
    let mut closed: Vec<(String, String)> = st
        .tasks
        .iter()
        .filter(|(id, e)| e.end.is_some() && Some(id.as_str()) != st.current.as_deref())
        .map(|(id, e)| (e.ended.clone().unwrap_or_default(), id.clone()))
        .collect();
    closed.sort_by(|a, b| b.0.cmp(&a.0));
    let to_archive: Vec<String> = closed
        .into_iter()
        .skip(args.keep_recent)
        .map(|(_, id)| id)
        .collect();

    if args.dry_run {
        println!(
            "would archive {archived_rows} roadmap row(s) into {} and {} ledger entr{} into {}",
            archive_path(cwd).display(),
            to_archive.len(),
            if to_archive.len() == 1 { "y" } else { "ies" },
            state_archive_path(cwd).display()
        );
        return Ok(());
    }

    if archived_rows > 0 {
        write_atomic(&road, &new_road)?;
        write_atomic(&archive_path(cwd), &archive_text)?;
    }

    if !to_archive.is_empty() {
        let path = state_archive_path(cwd);
        let mut archived: serde_json::Value = std::fs::read_to_string(&path)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_else(|| serde_json::json!({"version": 1, "tasks": {}}));
        let tasks = archived
            .get_mut("tasks")
            .and_then(|v| v.as_object_mut())
            .expect("archive shape");
        for id in &to_archive {
            if let Some(entry) = st.tasks.remove(id) {
                tasks.insert(id.clone(), serde_json::to_value(&entry)?);
            }
        }
        archived["updated"] = serde_json::Value::String(now_iso());
        write_atomic(&path, &(serde_json::to_string_pretty(&archived)? + "\n"))?;
        state::save_locked(cwd, &mut st)?;
    }

    let mut change = format!("{archived_rows} closed rows");
    if !to_archive.is_empty() {
        change.push_str(&format!(", {} ledger entries", to_archive.len()));
    }
    wstore::commit(cwd, &format!("archive: {change}"));

    println!(
        "archived {archived_rows} roadmap row(s); moved {} ledger entr{}",
        to_archive.len(),
        if to_archive.len() == 1 { "y" } else { "ies" }
    );
    Ok(())
}

/// Insert rows into an existing section table, or append a new section block.
fn append_rows(text: &str, section: &str, rows: &[String]) -> String {
    let heading = format!("## {section}");
    if let Some(start) = text.find(&heading) {
        let after = start + heading.len();
        let end = text[after..]
            .find("\n## ")
            .map(|i| after + i)
            .unwrap_or(text.len());
        let region = text[after..end].trim_end_matches('\n');
        let mut out = String::new();
        out.push_str(&text[..after]);
        out.push_str(region);
        out.push('\n');
        for r in rows {
            out.push_str(r);
            out.push('\n');
        }
        out.push_str(&text[end..]);
        return out;
    }
    let mut out = text.trim_end().to_string();
    out.push_str(&format!(
        "\n\n## {section}\n\n| # | Task | Doc | Status | Defer | Effect |\n\
         |---|------|-----|--------|-------|--------|\n"
    ));
    for r in rows {
        out.push_str(r);
        out.push('\n');
    }
    out
}

/// All ids known to the archive, for next-id computation after archiving.
pub fn archived_ids_text(cwd: &Path) -> String {
    std::fs::read_to_string(archive_path(cwd)).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn append_creates_then_reuses_section() {
        let t = "# Archive\n";
        let t = append_rows(t, "perf", &["| 01 | a | — | done | 0 | |".into()]);
        assert!(t.contains("## perf"));
        let t = append_rows(&t, "perf", &["| 02 | b | — | done | 0 | |".into()]);
        assert_eq!(t.matches("## perf").count(), 1);
        assert!(t.contains("| 02 | b |"));
    }
}
