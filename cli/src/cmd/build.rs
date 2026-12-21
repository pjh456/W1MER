//! `build`: regenerate `.w1mer/doc_graph.json` from the content files.
//!
//! The series INDEX files are retired: humans read the archive through the
//! CLI (`list`/`brief`/`show`), scripts read the graph. Nodes are tasks and
//! documents; edges come from five sources:
//!
//! - `roadmap_doc` — a task's `doc` field resolves to a document.
//! - `frontmatter_task` — a document's frontmatter `task` field.
//! - `body_ref` — a document's body mentions another document's path.
//! - `task_parent` — the task tree's directory hierarchy (path prefix).
//! - `task_sidecar` — a task-side document (`plan.md`/`review.md`/
//!   `results.md` inside a task directory) belongs to that task by location.
//!
//! `tasks_archive/` and cold archives (tarballs) are not edge sources:
//! only the live `tasks/` tree and the live series directories are scanned.
//! The graph also carries a `domains` view: the `results.md` sidecars
//! grouped by their task's section.

use anyhow::Result;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::OnceLock;

use super::series::{collect_files, doc_token_candidates};
use crate::cmd::sidecar;
use crate::frontmatter;
use crate::schema::Schema;
use crate::tasks;
use crate::util::{write_atomic, PLANNING_DIR};
use crate::wstore;

/// The graph file `w1mer build` writes (under `.w1mer/`).
pub const GRAPH_NAME: &str = "doc_graph.json";

pub fn run_build(cwd: &Path, schema: &Schema) -> Result<()> {
    // `build` reads every content file and rewrites the graph; a concurrent
    // `new`/`set`/`adopt` must not interleave with that scan.
    let _guard = crate::state::lock(cwd)?;
    let (docs, edges) = build_inner(cwd, schema)?;
    wstore::commit_paths(
        cwd,
        &format!("build: doc_graph {docs} docs / {edges} edges"),
        &[GRAPH_NAME],
    );
    Ok(())
}

/// Build without taking the lock; callers that already hold it use this.
/// Returns the doc and edge counts written to the graph.
pub(crate) fn build_inner(cwd: &Path, schema: &Schema) -> Result<(usize, usize)> {
    build_inner_with(cwd, schema, false)
}

/// Like [`build_inner`], but suppress the progress line.
pub(crate) fn build_inner_quiet(cwd: &Path, schema: &Schema) -> Result<(usize, usize)> {
    build_inner_with(cwd, schema, true)
}

fn build_inner_with(cwd: &Path, schema: &Schema, quiet: bool) -> Result<(usize, usize)> {
    let root = cwd.join(PLANNING_DIR);

    // One node per document of every series type, plus one per task. Doc
    // endpoints are keyed by the path under `.w1mer/` (`doc:detail/01.md`):
    // ids alone can collide across types.
    let mut doc_nodes: BTreeMap<String, serde_json::Value> = BTreeMap::new();
    // `.w1mer`-relative path -> doc endpoint key, and file name -> keys.
    let mut by_rel: BTreeMap<String, String> = BTreeMap::new();
    let mut by_file: BTreeMap<String, Vec<String>> = BTreeMap::new();
    // (endpoint key, frontmatter task, body) per document, for the edge scan.
    let mut docs: Vec<(String, String, String)> = Vec::new();

    for (name, tdef) in schema.ordered_types() {
        if name == "task" {
            continue;
        }
        let files = collect_files(cwd, tdef)?;
        for (id, path) in &files {
            let (meta, body) = frontmatter::read(path)?;
            let rel = path
                .strip_prefix(&root)
                .unwrap_or(path)
                .to_string_lossy()
                .replace('\\', "/");
            let key = format!("doc:{rel}");
            let node = serde_json::json!({
                "kind": "doc",
                "id": id,
                "type": name,
                "path": format!("{PLANNING_DIR}/{rel}"),
                "title": frontmatter::get(&meta, "title").unwrap_or(""),
                "state": frontmatter::get(&meta, "state").unwrap_or(""),
            });
            doc_nodes.insert(key.clone(), node);
            by_rel.insert(rel.clone(), key.clone());
            if let Some(file) = path.file_name().and_then(|n| n.to_str()) {
                by_file
                    .entry(file.to_string())
                    .or_default()
                    .push(key.clone());
            }
            docs.push((
                key,
                frontmatter::get(&meta, "task").unwrap_or("").to_string(),
                body,
            ));
        }
    }

    // Task-side documents: slot files inside the task directories are doc
    // nodes too; they belong to their task by location (`task_sidecar`).
    let mut sidecars: Vec<sidecar::Sidecar> = Vec::new();
    for sc in sidecar::walk_all(cwd) {
        let (meta, body) = frontmatter::read(&sc.path)?;
        let key = format!("doc:{}", sc.rel);
        let id = frontmatter::get(&meta, "id")
            .map(str::to_string)
            .unwrap_or_else(|| {
                sc.path
                    .file_stem()
                    .and_then(|n| n.to_str())
                    .unwrap_or(sc.role)
                    .to_string()
            });
        let node = serde_json::json!({
            "kind": "doc",
            "id": id,
            "type": sc.role,
            "path": format!("{PLANNING_DIR}/{}", sc.rel),
            "title": frontmatter::get(&meta, "title").unwrap_or(""),
            "state": frontmatter::get(&meta, "state").unwrap_or(""),
        });
        doc_nodes.insert(key.clone(), node);
        by_rel.insert(sc.rel.clone(), key.clone());
        if let Some(file) = sc.path.file_name().and_then(|n| n.to_str()) {
            by_file
                .entry(file.to_string())
                .or_default()
                .push(key.clone());
        }
        docs.push((
            key,
            frontmatter::get(&meta, "task").unwrap_or("").to_string(),
            body,
        ));
        sidecars.push(sc);
    }

    // Task nodes come from the live task tree; a frontmatter `task` that
    // names an absent task still gets a node so the edge resolves. The
    // parent/child edges follow the directory hierarchy, not the dotted id.
    let task_files = tasks::walk_files(&root.join(tasks::TASKS_DIR))?;
    let all_tasks = tasks::load_all(cwd)?;
    let mut task_ids: BTreeSet<String> = task_files.iter().map(|f| f.id.clone()).collect();

    let mut edges: BTreeSet<(String, String, String)> = BTreeSet::new();

    // Edge source 0b: a task-side document belongs to its task by location.
    for sc in &sidecars {
        edges.insert((
            "task_sidecar".into(),
            format!("doc:{}", sc.rel),
            format!("task:{}", sc.task),
        ));
    }

    // Edge source 0: the task tree's path hierarchy (archived trees are not
    // a source).
    for f in &task_files {
        if let Some(parent) = &f.parent {
            task_ids.insert(parent.clone());
            edges.insert((
                "task_parent".into(),
                format!("task:{parent}"),
                format!("task:{}", f.id),
            ));
        }
    }

    // Edge source 1: task `doc` fields (archived tasks are not a source).
    for t in &all_tasks {
        let token = t.doc.split_whitespace().next().unwrap_or("");
        if token.is_empty() || token == "—" || token == "-" {
            continue;
        }
        let Some(key) = doc_token_candidates(cwd, schema, token)
            .into_iter()
            .find_map(|c| {
                let rel = c
                    .strip_prefix(&root)
                    .ok()?
                    .to_string_lossy()
                    .replace('\\', "/");
                by_rel.get(&rel).cloned()
            })
        else {
            continue;
        };
        edges.insert(("roadmap_doc".into(), key, format!("task:{}", t.id)));
    }

    // Edge source 2: frontmatter `task`; edge source 3: doc paths in bodies.
    for (key, task, body) in &docs {
        if !task.is_empty() {
            task_ids.insert(task.clone());
            edges.insert((
                "frontmatter_task".into(),
                key.clone(),
                format!("task:{task}"),
            ));
        }
        for token in body_md_tokens(body) {
            // Normalize `./x.md` and `.w1mer/x.md` to the archive-relative
            // form the lookup tables are keyed by.
            let mut token = token;
            if let Some(t) = token.strip_prefix("./") {
                token = t.to_string();
            } else if let Some(t) = token.strip_prefix(".w1mer/") {
                token = t.to_string();
            }
            let target = by_rel.get(&token).cloned().or_else(|| {
                let file = token.rsplit('/').next().unwrap_or(&token);
                by_file.get(file).and_then(|v| v.first()).cloned()
            });
            if let Some(target) = target {
                if &target != key {
                    edges.insert(("body_ref".into(), key.clone(), target));
                }
            }
        }
    }

    // Emit: tasks first (sorted), then docs (sorted by endpoint).
    let mut nodes: Vec<serde_json::Value> = task_ids
        .iter()
        .map(|id| serde_json::json!({"kind": "task", "id": id}))
        .collect();
    nodes.extend(doc_nodes.values().cloned());
    let edge_list: Vec<serde_json::Value> = edges
        .iter()
        .map(|(via, from, to)| serde_json::json!({"via": via, "from": from, "to": to}))
        .collect();
    // The domains view: the results sidecars grouped by their task's
    // section — the domain log the retired `results/` series used to keep.
    let section_of: BTreeMap<&str, &str> = all_tasks
        .iter()
        .map(|t| (t.id.as_str(), t.section.as_str()))
        .collect();
    let mut domains: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for sc in &sidecars {
        if sc.role == "results" {
            let section = section_of
                .get(sc.task.as_str())
                .copied()
                .unwrap_or("")
                .to_string();
            domains.entry(section).or_default().push(sc.rel.clone());
        }
    }
    let graph = serde_json::json!({
        "version": 1,
        "nodes": nodes,
        "edges": edge_list,
        "domains": domains,
    });
    write_atomic(
        &root.join(GRAPH_NAME),
        &(serde_json::to_string_pretty(&graph)? + "\n"),
    )?;

    let doc_count = doc_nodes.len();
    let edge_count = edges.len();
    if !quiet {
        let rel = root.join(GRAPH_NAME);
        let rel = rel.strip_prefix(cwd).unwrap_or(&rel);
        println!(
            "built {}  ({} docs, {} edges)",
            rel.display(),
            doc_count,
            edge_count
        );
    }
    Ok((doc_count, edge_count))
}

/// `.md` path tokens in a document body (Unicode-aware, so CJK file names
/// survive). Resolution against the real doc set happens in the caller.
pub(crate) fn body_md_tokens(body: &str) -> Vec<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let re = RE.get_or_init(|| regex::Regex::new(r"[\w./-]+\.md").unwrap());
    re.find_iter(body).map(|m| m.as_str().to_string()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cmd::new::NewArgs;
    use crate::cmd::roadmap_cmds::{run_set_task, SetTaskArgs};
    use crate::schema::Schema;

    fn detail_args(title: &'static str) -> NewArgs<'static> {
        NewArgs {
            kind: "detail",
            parent: None,
            title: Some(title),
            doc: None,
            slug: None,
            domain: None,
            state: None,
            section: None,
        }
    }

    #[test]
    fn graph_covers_the_three_edge_sources_and_index_is_gone() {
        let tmp = tempfile::tempdir().unwrap();
        let cwd = tmp.path();
        crate::cmd::init::run(cwd).unwrap();
        let schema = Schema::load(cwd).unwrap();

        // Doc A (detail/01.md): gains a frontmatter `task: 13` — the task has
        // no ROADMAP row, so the graph must add the node itself.
        crate::cmd::new::run_new(cwd, &schema, &detail_args("A")).unwrap();
        let a = cwd.join(".w1mer/detail/01.md");
        let (mut meta, body) = frontmatter::read(&a).unwrap();
        frontmatter::set(&mut meta, "task", "13");
        frontmatter::write(&a, &meta, &body).unwrap();

        // Task 12's Doc cell points at doc A (roadmap_doc edge).
        run_set_task(
            cwd,
            &Schema::load(cwd).unwrap(),
            &SetTaskArgs {
                id: "12",
                state: None,
                effect: None,
                section: None,
                register_if_missing: true,
                title: Some("任务十二"),
                doc: Some("detail/01.md"),
                auto_close: true,
                goal: None,
                acceptance: Vec::new(),
            },
        )
        .unwrap();

        // Doc B (detail/02.md) mentions doc A in its body (body_ref edge).
        crate::cmd::new::run_new(cwd, &Schema::load(cwd).unwrap(), &detail_args("B")).unwrap();
        let b = cwd.join(".w1mer/detail/02.md");
        let (meta_b, mut body_b) = frontmatter::read(&b).unwrap();
        body_b.push_str("\n参见 detail/01.md。\n");
        frontmatter::write(&b, &meta_b, &body_b).unwrap();

        let (docs, edges) = build_inner(cwd, &Schema::load(cwd).unwrap()).unwrap();
        assert_eq!((docs, edges), (2, 3));

        let graph: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(cwd.join(".w1mer/doc_graph.json")).unwrap(),
        )
        .unwrap();
        let nodes = graph["nodes"].as_array().unwrap();
        assert!(nodes.iter().any(|n| n["kind"] == "task" && n["id"] == "12"));
        assert!(nodes.iter().any(|n| n["kind"] == "task" && n["id"] == "13"));
        assert!(nodes
            .iter()
            .any(|n| n["kind"] == "doc" && n["id"] == "01" && n["type"] == "detail"));

        let edge_list = graph["edges"].as_array().unwrap();
        let has = |via: &str, from: &str, to: &str| {
            edge_list
                .iter()
                .any(|e| e["via"] == via && e["from"] == from && e["to"] == to)
        };
        assert!(has("roadmap_doc", "doc:detail/01.md", "task:12"));
        assert!(has("frontmatter_task", "doc:detail/01.md", "task:13"));
        assert!(has("body_ref", "doc:detail/02.md", "doc:detail/01.md"));

        // INDEX retirement: `init` no longer scaffolds series INDEX files and
        // `build` writes only the graph.
        assert!(!cwd.join(".w1mer/detail/INDEX.md").exists());
        assert!(!cwd.join(".w1mer/review/INDEX.md").exists());
        assert!(!cwd.join(".w1mer/bug_reason/INDEX.md").exists());
    }

    #[test]
    fn body_tokens_cover_cjk_and_bare_names() {
        let tokens = body_md_tokens("看 detail/根因_分析.md 和 B107.md，还有 ./review/R_01.md");
        assert!(
            tokens.contains(&"detail/根因_分析.md".to_string()),
            "{tokens:?}"
        );
        assert!(tokens.contains(&"B107.md".to_string()), "{tokens:?}");
        // The `./` prefix survives tokenization; the caller normalizes it.
        assert!(
            tokens.contains(&"./review/R_01.md".to_string()),
            "{tokens:?}"
        );
    }
}
