//! `list`: human and JSON views over the archive.
//!
//! The human task view is the read path of a long ROADMAP, so it stays on a
//! hard budget: one short line per row by default, `--full` for the old
//! detail view, `--id` for a single full row. `--json` is machine-facing
//! and keeps every field.

use anyhow::{anyhow, Result};
use std::path::Path;

use super::codebase::codebase_modules;
use super::series::{collect_files, entry_is_closed, preorder_sort};
use crate::frontmatter;
use crate::schema::{Schema, TypeDef};
use crate::util::PLANNING_DIR;

/// The flag set is the command surface; one argument per CLI flag.
#[allow(clippy::too_many_arguments)]
pub fn run_list(
    cwd: &Path,
    schema: &Schema,
    kind: Option<&str>,
    shown: &[&str],
    include_frozen: bool,
    json: bool,
    full: bool,
    all: bool,
    id: Option<&str>,
) -> Result<()> {
    if let Some(id) = id {
        return print_task_full(cwd, id);
    }

    let types: Vec<(&String, &TypeDef)> = match kind {
        Some(k) => {
            let t = schema.type_def(k)?;
            let name = schema.types.keys().find(|x| x.as_str() == k).unwrap();
            vec![(name, t)]
        }
        None => schema.ordered_types(),
    };

    if json {
        let mut root = serde_json::Map::new();
        if kind.is_none() || kind == Some("task") {
            let text = std::fs::read_to_string(cwd.join(PLANNING_DIR).join("ROADMAP.md"))
                .unwrap_or_default();
            let open_states = schema
                .types
                .get("task")
                .map(|t| t.open_states.as_slice())
                .unwrap_or(&[]);
            let tasks: Vec<serde_json::Value> = crate::roadmap::ordered_rows(
                &text,
                include_frozen,
                &schema.frozen_sections,
                open_states,
            )
            .into_iter()
            .filter(|r| shown.contains(&r.status()))
            .map(|r| {
                serde_json::json!({
                    "id": r.id,
                    "section": r.section,
                    "title": r.title(),
                    "doc": r.doc(),
                    "status": r.status(),
                    "defer": r.defer(),
                })
            })
            .collect();
            root.insert("tasks".into(), serde_json::Value::Array(tasks));
        }
        let mut type_map = serde_json::Map::new();
        for (name, tdef) in &types {
            if name.as_str() == "task" {
                continue;
            }
            let files = collect_files(cwd, tdef)?;
            let mut entries = Vec::new();
            for id in preorder_sort(files.keys().cloned().collect(), &tdef.domains) {
                let meta = frontmatter::read_meta(&files[&id])?;
                let mut obj = serde_json::Map::new();
                for (k, v) in meta {
                    obj.insert(k, serde_json::Value::String(v));
                }
                obj.insert(
                    "file".into(),
                    serde_json::Value::String(
                        files[&id]
                            .file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or("-")
                            .to_string(),
                    ),
                );
                entries.push(serde_json::Value::Object(obj));
            }
            type_map.insert(name.to_string(), serde_json::Value::Array(entries));
        }
        if kind.is_none() {
            root.insert("types".into(), serde_json::Value::Object(type_map));
            root.insert(
                "codebase_modules".into(),
                serde_json::json!(codebase_modules(cwd)),
            );
        } else if kind != Some("task") {
            root.insert("entries".into(), serde_json::Value::Object(type_map));
        }
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::Value::Object(root))?
        );
        return Ok(());
    }

    for (name, tdef) in types {
        if name == "task" {
            crate::cmd::roadmap_cmds::print_tasks(cwd, schema, shown, include_frozen, full)?;
            continue;
        }
        let files = collect_files(cwd, tdef)?;
        if files.is_empty() {
            continue;
        }
        println!("\n[{name}]");
        let cols: Vec<&str> = if tdef.index.is_empty() {
            vec!["id", "state", "title"]
        } else {
            tdef.index.iter().map(String::as_str).collect()
        };
        for id in preorder_sort(files.keys().cloned().collect(), &tdef.domains) {
            let meta = frontmatter::read_meta(&files[&id])?;
            // Series entries mirror the INDEX split: closed entries sink and
            // only `--all` brings them back.
            if !all && entry_is_closed(tdef, &meta) {
                continue;
            }
            let vals: Vec<String> = cols
                .iter()
                .map(|col| match *col {
                    "doc" => files[&id]
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("-")
                        .to_string(),
                    other => frontmatter::get(&meta, other).unwrap_or("-").to_string(),
                })
                .collect();
            println!("  {}", vals.join("  "));
        }
    }
    if kind.is_none() {
        let mods = codebase_modules(cwd);
        if !mods.is_empty() {
            println!("\n[codebase]");
            let idx = cwd.join(PLANNING_DIR).join("codebase").join("INDEX.md");
            let text = std::fs::read_to_string(idx).unwrap_or_default();
            for line in text.lines() {
                let t = line.trim();
                if !t.starts_with('|') || !t.ends_with('|') {
                    continue;
                }
                let cells: Vec<&str> = t[1..t.len() - 1].split('|').map(str::trim).collect();
                if cells.len() < 3 || cells[0] == "module" || cells[0].chars().all(|c| c == '-') {
                    continue;
                }
                println!("  {:<12} {:<24} {}", cells[0], cells[1], cells[2]);
            }
        }
    }
    Ok(())
}

/// Full text of one task row: every cell, the Effect column included.
///
/// `archive` moves closed rows to `ROADMAP_ARCHIVE.md`, so a lookup of an
/// archived task keeps working.
fn print_task_full(cwd: &Path, id: &str) -> Result<()> {
    let row = task_row(cwd, id)
        .ok_or_else(|| anyhow!("task {id} not found in ROADMAP.md or ROADMAP_ARCHIVE.md"))?;
    println!("task {} [{}]", row.id, row.section);
    println!("  title:  {}", row.title());
    println!("  doc:    {}", row.doc());
    println!("  state:  {}", row.status());
    println!("  defer:  {}", row.defer());
    println!("  effect: {}", row.cells[4]);
    Ok(())
}

/// A task row by id, live roadmap first, archive as fallback.
///
/// The archive's sections carry `## <name>` headings but no `w1mer:task`
/// markers, so the fallback scans its rows line by line.
pub(crate) fn task_row(cwd: &Path, id: &str) -> Option<crate::roadmap::TaskRow> {
    let road = cwd.join(PLANNING_DIR).join("ROADMAP.md");
    if let Ok(text) = std::fs::read_to_string(&road) {
        if let Some(row) = crate::roadmap::all_rows(&text)
            .into_iter()
            .find(|r| r.id == id)
        {
            return Some(row);
        }
    }
    let arch = cwd.join(PLANNING_DIR).join("ROADMAP_ARCHIVE.md");
    let text = std::fs::read_to_string(arch).ok()?;
    let mut section = String::from("-");
    for line in text.lines() {
        if let Some(name) = line.strip_prefix("## ") {
            section = name.trim().to_string();
            continue;
        }
        if let Some((row_id, cells, raw_len)) = crate::roadmap::parse_row(line) {
            if row_id == id {
                return Some(crate::roadmap::TaskRow {
                    section,
                    id: row_id,
                    cells,
                    raw_len,
                });
            }
        }
    }
    None
}
