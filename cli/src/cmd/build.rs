//! `build`: regenerate INDEX files from the content files.

use anyhow::Result;
use std::path::Path;

use super::series::{collect_files, entry_is_closed, preorder_sort};
use crate::frontmatter;
use crate::schema::Schema;
use crate::util::{write_atomic, PLANNING_DIR};
use crate::wstore;

pub fn run_build(cwd: &Path, schema: &Schema) -> Result<()> {
    // `build` reads every content file and rewrites INDEX.md; a concurrent
    // `new`/`set`/`adopt` must not interleave with that scan.
    let _guard = crate::state::lock(cwd)?;
    let n = build_inner(cwd, schema)?;
    wstore::commit(cwd, &format!("build: regen {n} indexes"));
    Ok(())
}

/// Build without taking the lock; callers that already hold it use this.
/// Returns the number of INDEX files rewritten.
pub(crate) fn build_inner(cwd: &Path, schema: &Schema) -> Result<usize> {
    build_inner_with(cwd, schema, false)
}

/// Like [`build_inner`], but suppress the per-index progress lines.
pub(crate) fn build_inner_quiet(cwd: &Path, schema: &Schema) -> Result<usize> {
    build_inner_with(cwd, schema, true)
}

fn build_inner_with(cwd: &Path, schema: &Schema, quiet: bool) -> Result<usize> {
    let root = cwd.join(PLANNING_DIR);
    let mut rebuilt = 0usize;
    for (name, tdef) in schema.ordered_types() {
        if name == "task" {
            continue;
        }
        let dir = root.join(&tdef.dir);
        let idx = dir.join("INDEX.md");
        if !idx.exists() {
            continue;
        }
        let files = collect_files(cwd, tdef)?;
        let mut ids: Vec<String> = files.keys().cloned().collect();
        if !tdef.domains.is_empty() {
            ids = preorder_sort(ids, &tdef.domains);
        } else {
            ids = preorder_sort(ids, &[]);
        }
        let cols = if tdef.index.is_empty() {
            vec![
                "id".to_string(),
                "title".to_string(),
                "state".to_string(),
                "doc".to_string(),
            ]
        } else {
            tdef.index.clone()
        };
        let mut rows = Vec::new();
        let mut closed_rows = Vec::new();
        for id in &ids {
            let meta = frontmatter::read_meta(&files[id])?;
            let vals: Vec<String> = cols
                .iter()
                .map(|c| {
                    if c == "doc" {
                        let fname = files[id].file_name().and_then(|n| n.to_str()).unwrap_or("");
                        format!("[{fname}]({fname})")
                    } else {
                        crate::util::esc_cell(frontmatter::get(&meta, c).unwrap_or(""))
                    }
                })
                .collect();
            let row = format!("| {} |", vals.join(" | "));
            // The INDEX mirrors the read path: open entries stay on top,
            // closed ones sink into a `## 已闭合` section below.
            if entry_is_closed(tdef, &meta) {
                closed_rows.push(row);
            } else {
                rows.push(row);
            }
        }
        if !closed_rows.is_empty() {
            let header = format!("| {} |", cols.join(" | "));
            let sep = format!("|{}|", vec!["---"; cols.len()].join("|"));
            rows.push(String::new());
            rows.push("## 已闭合".to_string());
            rows.push(String::new());
            rows.push(header);
            rows.push(sep);
            rows.extend(closed_rows);
        }
        let text = std::fs::read_to_string(&idx)?;
        if !text.contains("<!-- w1mer:rows -->") || !text.contains("<!-- /w1mer:rows -->") {
            continue;
        }
        let text = replace_marked_block(&text, &rows);
        write_atomic(&idx, &text)?;
        rebuilt += 1;
        if !quiet {
            let rel = idx.strip_prefix(cwd).unwrap_or(&idx);
            println!("built {}  ({} rows)", rel.display(), rows.len());
        }
    }
    Ok(rebuilt)
}

fn replace_marked_block(text: &str, rows: &[String]) -> String {
    let start_tag = "<!-- w1mer:rows -->";
    let end_tag = "<!-- /w1mer:rows -->";
    let Some(start) = text.find(start_tag) else {
        return text.to_string();
    };
    let body_start = start + start_tag.len();
    let Some(end_rel) = text[body_start..].find(end_tag) else {
        return text.to_string();
    };
    let end = body_start + end_rel;
    format!(
        "{}\n{}\n{}",
        &text[..body_start],
        rows.join("\n"),
        &text[end..]
    )
}
