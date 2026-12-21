//! `new`: create a roadmap row or a typed detail document.

use anyhow::{bail, Result};
use std::path::Path;

use super::series::{body_for, collect_files, next_id, valid_state};
use crate::frontmatter;
use crate::schema::Schema;
use crate::util::{slugify, write_atomic, PLANNING_DIR};
use crate::wstore;

pub struct NewArgs<'a> {
    pub kind: &'a str,
    pub parent: Option<&'a str>,
    pub title: Option<&'a str>,
    pub doc: Option<&'a str>,
    pub slug: Option<&'a str>,
    pub domain: Option<&'a str>,
    pub state: Option<&'a str>,
    pub section: Option<&'a str>,
}

pub fn run_new(cwd: &Path, schema: &Schema, args: &NewArgs<'_>) -> Result<()> {
    let tdef = schema.type_def(args.kind)?;
    if args.kind == "task" {
        return new_task(cwd, schema, args);
    }
    // Two agents may create documents of the same type concurrently; id
    // allocation and the write must be one critical section.
    let _guard = crate::state::lock(cwd)?;
    let files = collect_files(cwd, tdef)?;
    let state = args
        .state
        .map(str::to_string)
        .or_else(|| schema.default_str("new", "state"))
        .unwrap_or_else(|| tdef.first_state().to_string());
    valid_state(tdef, &state)?;

    let mut existing: Vec<String> = files.keys().cloned().collect();
    existing.extend(tdef.static_items.iter().cloned());
    let nid = next_id(tdef, args.parent, args.domain, &existing);
    if nid.contains('{') {
        bail!(
            "id template {:?} did not resolve to an id (resolved: {nid:?})",
            tdef.id
        );
    }
    if files.contains_key(&nid) {
        bail!("id {nid} already exists");
    }
    let title = args
        .title
        .unwrap_or(&format!("{} {nid}", args.kind))
        .to_string();
    let mut meta = frontmatter::Meta::new();
    meta.push(("id".into(), nid.clone()));
    meta.push(("title".into(), title.clone()));
    meta.push(("state".into(), state.clone()));
    if let Some(parent) = args.parent {
        meta.push(("task".into(), parent.to_string()));
    }
    if let Some(domain) = args.domain {
        meta.push(("domain".into(), domain.to_string()));
    }
    let slug = args
        .slug
        .map(str::to_string)
        .unwrap_or_else(|| slugify(&title));
    let fname = tdef
        .file_pattern()
        .replace("{id}", &nid)
        .replace("{slug}", &slug);
    let dir = cwd.join(PLANNING_DIR).join(&tdef.dir);
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(&fname);
    if path.exists() {
        bail!("refusing to overwrite existing file: {}", path.display());
    }
    let body = body_for(cwd, args.kind, schema.zh(), &nid, &state, &title)?;
    frontmatter::write(&path, &meta, &body)?;
    if tdef.links_to_task_doc(args.kind) {
        if let Some(parent) = args.parent {
            link_parent_doc(cwd, parent, &path)?;
        }
    }
    let rel = path.strip_prefix(cwd).unwrap_or(&path);
    println!("created {}  (id={nid})", rel.display());
    wstore::commit(cwd, &new_message(args.kind, &nid, args.parent));
    Ok(())
}

/// `<verb>: <object> <change>` — the nested repo's machine-generated message.
fn new_message(kind: &str, nid: &str, parent: Option<&str>) -> String {
    match parent {
        Some(p) => format!("new: {kind} {nid} (parent {p})"),
        None => format!("new: {kind} {nid}"),
    }
}

/// Point a task's empty `Doc` cell at the detail card just created for it.
///
/// The explorer runs `new detail --parent <task>` but often forgets the second
/// `set task --doc` call, leaving a readiness-backlog warning in `doctor`.
fn link_parent_doc(cwd: &Path, task: &str, path: &Path) -> Result<()> {
    let road = cwd.join(PLANNING_DIR).join("ROADMAP.md");
    if !road.exists() {
        return Ok(());
    }
    let text = std::fs::read_to_string(&road)?;
    let Some(row) = crate::roadmap::all_rows(&text)
        .into_iter()
        .find(|r| r.id == task)
    else {
        return Ok(());
    };
    let current = row.doc().trim();
    if !current.is_empty() && current != "—" && current != "-" {
        return Ok(());
    }
    let rel = path
        .strip_prefix(cwd.join(PLANNING_DIR))
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/");
    let text = crate::roadmap::set_row(&text, task, None, None, None, Some(&rel))?;
    write_atomic(&road, &text)?;
    println!("linked task {task} Doc -> {rel}");
    Ok(())
}

fn new_task(cwd: &Path, schema: &Schema, args: &NewArgs<'_>) -> Result<()> {
    let road = cwd.join(PLANNING_DIR).join("ROADMAP.md");
    if !road.exists() {
        bail!(".w1mer/ROADMAP.md missing (run 'w1mer init')");
    }
    let _guard = crate::state::lock(cwd)?;
    let text = std::fs::read_to_string(&road)?;
    // Archived ids still occupy numbers: never reissue one.
    let mut ids_text = text.clone();
    ids_text.push('\n');
    ids_text.push_str(&crate::cmd::archive_cmd::archived_ids_text(cwd));
    let nid = crate::roadmap::next_task_id(&ids_text, args.parent);
    if crate::roadmap::task_ids(&text).contains(&nid) {
        bail!("task {nid} already exists");
    }
    let section = args
        .section
        .map(str::to_string)
        .or_else(|| {
            // A child row belongs in its parent's section, so walk the parent
            // and its ancestor prefixes until one resolves.
            let mut id = args.parent?;
            loop {
                if let Some(s) = crate::roadmap::row_section(&text, id) {
                    return Some(s);
                }
                let (ancestor, _) = id.rsplit_once('.')?;
                id = ancestor;
            }
        })
        .or_else(|| schema.default_str("new", "section"))
        .or_else(|| crate::roadmap::first_section(&text))
        .unwrap_or_else(|| "perf".to_string());
    let title = args
        .title
        .map(str::to_string)
        .unwrap_or_else(|| format!("task {nid}"));
    let doc = args.doc.unwrap_or("—");
    let text = crate::roadmap::insert_row(&text, &nid, &title, doc, &section)?;
    write_atomic(&road, &text)?;
    println!("added task {nid}: {title}  [{section}]");
    wstore::commit(cwd, &new_message("task", &nid, args.parent));
    Ok(())
}
