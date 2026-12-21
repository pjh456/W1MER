//! `w1mer orphans`: structurally dead documents.
//!
//! A document is an orphan when the doc graph has no path from it to an open
//! task: every task it links to (frontmatter `task`, a task's `doc` field)
//! is closed, and no live document mentions it in its body. Orphans are the
//! archive's structural garbage — the work they described is finished.
//!
//! Liveness is a fixed point over the graph: an open task makes the docs that
//! point at it alive, and a `body_ref` edge makes both endpoints alive once
//! either one is (a doc mentioned by a live doc is still being read). Task
//! ids that name no task file count as closed.
//!
//! `--archive` packs the orphans into `.w1mer/archive/gc_<date>.tar.zst`
//! (verified readable before anything is deleted) and removes them from the
//! hot tree, then rebuilds the graph.

use anyhow::{bail, Context, Result};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use super::build::{build_inner_quiet, GRAPH_NAME};
use crate::schema::Schema;
use crate::tasks;
use crate::util::{today_iso, PLANNING_DIR};
use crate::wstore;

/// One orphan document, as the graph describes it.
#[derive(Debug, Clone)]
pub struct OrphanDoc {
    /// `.w1mer/`-relative path (`detail/01.md`).
    pub rel: String,
    pub id: String,
    pub doc_type: String,
    pub state: String,
}

pub struct OrphansArgs {
    /// Restrict to one document type.
    pub series: Option<String>,
    /// Machine-readable output.
    pub json: bool,
    /// Pack into the cold archive and remove from the hot tree.
    pub archive: bool,
}

pub fn run(cwd: &Path, schema: &Schema, args: &OrphansArgs) -> Result<()> {
    // The graph is the input, and `--archive` mutates: hold the lock across
    // the rebuild, the pack and the deletion.
    let _guard = crate::state::lock(cwd)?;
    // Orphans are a graph query: the graph must be fresh.
    build_inner_quiet(cwd, schema)?;
    let mut orphans = compute(cwd, schema)?;
    if let Some(series) = &args.series {
        orphans.retain(|d| d.doc_type == *series);
    }

    if args.archive && !orphans.is_empty() {
        let dest = pack(cwd, &orphans)?;
        let root = cwd.join(PLANNING_DIR);
        let mut touched: Vec<PathBuf> = Vec::with_capacity(orphans.len() + 1);
        for d in &orphans {
            let path = root.join(&d.rel);
            std::fs::remove_file(&path)?;
            touched.push(path);
        }
        build_inner_quiet(cwd, schema)?;
        touched.push(root.join(GRAPH_NAME));
        wstore::commit_paths(
            cwd,
            &format!("orphans: archived {} doc(s)", orphans.len()),
            &touched,
        );
        if args.json {
            let out = serde_json::json!({
                "archived": orphans.len(),
                "archive": format!("{PLANNING_DIR}/archive/{}", dest.file_name().unwrap_or_default().to_string_lossy()),
                "paths": orphans.iter().map(|d| format!("{PLANNING_DIR}/{}", d.rel)).collect::<Vec<_>>(),
            });
            println!("{}", serde_json::to_string_pretty(&out)?);
        } else {
            for d in &orphans {
                println!("archived {PLANNING_DIR}/{}", d.rel);
            }
            println!(
                "orphans --archive: {} doc(s) into {}",
                orphans.len(),
                dest.display()
            );
        }
        return Ok(());
    }

    if args.json {
        let out = serde_json::json!({
            "count": orphans.len(),
            "orphans": orphans.iter().map(|d| serde_json::json!({
                "path": format!("{PLANNING_DIR}/{}", d.rel),
                "id": d.id,
                "type": d.doc_type,
                "state": d.state,
            })).collect::<Vec<_>>(),
        });
        println!("{}", serde_json::to_string_pretty(&out)?);
    } else if orphans.is_empty() {
        println!("orphans: none (every doc links to an open task)");
    } else {
        for d in &orphans {
            println!(
                "{PLANNING_DIR}/{}  ({}:{}, state {})",
                d.rel, d.doc_type, d.id, d.state
            );
        }
        println!(
            "orphans: {} doc(s) with no edge to an open task",
            orphans.len()
        );
    }
    Ok(())
}

/// Orphans from the graph currently on disk, without a rebuild. Returns an
/// empty vec when the graph is missing: read-only callers (doctor) report
/// what they can see.
pub fn orphans_on_disk(cwd: &Path, schema: &Schema) -> Vec<OrphanDoc> {
    compute(cwd, schema).unwrap_or_default()
}

/// The orphan computation: graph on disk + task-tree openness.
pub fn compute(cwd: &Path, schema: &Schema) -> Result<Vec<OrphanDoc>> {
    let path = cwd.join(PLANNING_DIR).join(GRAPH_NAME);
    let text = std::fs::read_to_string(&path)
        .with_context(|| format!("cannot read {}; run 'w1mer build' first", path.display()))?;
    let graph: serde_json::Value = serde_json::from_str(&text)?;

    // Doc nodes keyed by their endpoint (`doc:<rel>`), as the edges use.
    let mut docs: BTreeMap<String, OrphanDoc> = BTreeMap::new();
    for node in graph["nodes"].as_array().into_iter().flatten() {
        if node["kind"] != "doc" {
            continue;
        }
        let rel = node["path"]
            .as_str()
            .unwrap_or("")
            .trim_start_matches(&format!("{PLANNING_DIR}/"))
            .to_string();
        docs.insert(
            format!("doc:{rel}"),
            OrphanDoc {
                rel,
                id: node["id"].as_str().unwrap_or("").to_string(),
                doc_type: node["type"].as_str().unwrap_or("").to_string(),
                state: node["state"].as_str().unwrap_or("").to_string(),
            },
        );
    }

    // Open tasks come from the live task tree; a graph task node that names
    // no task (a frontmatter ghost) counts as closed.
    let open_states = schema
        .types
        .get("task")
        .map(|t| t.open_states.as_slice())
        .unwrap_or(&[]);
    let open: BTreeSet<String> = tasks::load_all(cwd)
        .unwrap_or_default()
        .into_iter()
        .filter(|t| t.is_open_in(open_states))
        .map(|t| t.id)
        .collect();

    // Liveness seed: a doc with a direct edge to an open task.
    let mut alive: BTreeSet<String> = BTreeSet::new();
    let mut body_edges: Vec<(String, String)> = Vec::new();
    for edge in graph["edges"].as_array().into_iter().flatten() {
        let (from, to) = (
            edge["from"].as_str().unwrap_or(""),
            edge["to"].as_str().unwrap_or(""),
        );
        if let Some(task) = to.strip_prefix("task:") {
            if from.starts_with("doc:") && open.contains(task) {
                alive.insert(from.to_string());
            }
        }
        if edge["via"] == "body_ref" && from.starts_with("doc:") && to.starts_with("doc:") {
            body_edges.push((from.to_string(), to.to_string()));
        }
    }

    // A `body_ref` keeps both endpoints alive: propagation to a fixed point.
    loop {
        let mut changed = false;
        for (from, to) in &body_edges {
            let f = alive.contains(from);
            let t = alive.contains(to);
            if f && !t {
                alive.insert(to.clone());
                changed = true;
            } else if t && !f {
                alive.insert(from.clone());
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }

    Ok(docs
        .into_values()
        .filter(|d| !alive.contains(&format!("doc:{}", d.rel)))
        .collect())
}

/// Pack the orphans into `.w1mer/archive/gc_<date>.tar.zst` and verify the
/// result reads back: every entry decodes and the entry set matches exactly.
/// Verification happens before the caller deletes anything from the hot tree.
fn pack(cwd: &Path, docs: &[OrphanDoc]) -> Result<PathBuf> {
    let root = cwd.join(PLANNING_DIR);
    let dir = root.join("archive");
    std::fs::create_dir_all(&dir)?;
    // A second run the same day must not overwrite the first cold archive.
    let today = today_iso();
    let mut dest = dir.join(format!("gc_{today}.tar.zst"));
    for n in 2.. {
        if !dest.exists() {
            break;
        }
        dest = dir.join(format!("gc_{today}_{n}.tar.zst"));
    }
    let tmp = dir.join(format!(
        "{}.tmp",
        dest.file_name().unwrap_or_default().to_string_lossy()
    ));
    {
        let file = std::fs::File::create(&tmp)?;
        let enc = zstd::stream::write::Encoder::new(file, 3)?;
        let mut tar = tar::Builder::new(enc);
        for d in docs {
            // Entries keep the `.w1mer/`-relative layout (`detail/01.md`).
            tar.append_path_with_name(root.join(&d.rel), &d.rel)?;
        }
        tar.into_inner()?.finish()?;
    }
    std::fs::rename(&tmp, &dest)?;
    verify(&dest, docs)?;
    Ok(dest)
}

fn verify(path: &Path, docs: &[OrphanDoc]) -> Result<()> {
    let file = std::fs::File::open(path)?;
    let dec = zstd::stream::read::Decoder::new(file)?;
    let mut ar = tar::Archive::new(dec);
    let mut names: BTreeSet<String> = BTreeSet::new();
    for entry in ar.entries()? {
        let entry = entry?;
        names.insert(entry.path()?.to_string_lossy().replace('\\', "/"));
    }
    let want: BTreeSet<String> = docs.iter().map(|d| d.rel.clone()).collect();
    if names != want {
        bail!(
            "archive verification failed: {} entr{} in {}, want {}",
            names.len(),
            if names.len() == 1 { "y" } else { "ies" },
            path.display(),
            want.len()
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cmd::new::NewArgs;
    use crate::cmd::roadmap_cmds::{run_set_task, SetTaskArgs};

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

    fn set_task(
        cwd: &Path,
        id: &'static str,
        state: Option<&str>,
        doc: Option<&str>,
        title: &'static str,
    ) {
        run_set_task(
            cwd,
            &Schema::load(cwd).unwrap(),
            &SetTaskArgs {
                id,
                state,
                effect: None,
                section: None,
                register_if_missing: true,
                title: Some(title),
                doc,
                auto_close: true,
                goal: None,
                acceptance: Vec::new(),
            },
        )
        .unwrap();
    }

    /// The fixture the spec asks for: doc A referenced by an open task,
    /// doc B only by a closed one, doc C by nobody.
    fn fixture() -> tempfile::TempDir {
        let tmp = tempfile::tempdir().unwrap();
        let cwd = tmp.path();
        crate::cmd::init::run(cwd).unwrap();
        crate::cmd::new::run_new(cwd, &Schema::load(cwd).unwrap(), &detail_args("甲")).unwrap();
        crate::cmd::new::run_new(cwd, &Schema::load(cwd).unwrap(), &detail_args("乙")).unwrap();
        crate::cmd::new::run_new(cwd, &Schema::load(cwd).unwrap(), &detail_args("丙")).unwrap();
        set_task(cwd, "12", None, Some("detail/01.md"), "开放任务");
        set_task(cwd, "13", Some("done"), Some("detail/02.md"), "闭合任务");
        build_inner_quiet(cwd, &Schema::load(cwd).unwrap()).unwrap();
        tmp
    }

    fn orphans_of(cwd: &Path) -> Vec<String> {
        compute(cwd, &Schema::load(cwd).unwrap())
            .unwrap()
            .into_iter()
            .map(|d| d.rel)
            .collect()
    }

    #[test]
    fn open_closed_and_unreferenced_split_correctly() {
        let tmp = fixture();
        let cwd = tmp.path();
        // A links to open task 12; B only to closed task 13; C links nowhere.
        assert_eq!(orphans_of(cwd), vec!["detail/02.md", "detail/03.md"]);

        // A live doc mentioning an orphan keeps it alive (body_ref, both ways).
        crate::cmd::new::run_new(cwd, &Schema::load(cwd).unwrap(), &detail_args("丁")).unwrap();
        let d = cwd.join(".w1mer/detail/04.md");
        let (mut meta, mut body) = crate::frontmatter::read(&d).unwrap();
        crate::frontmatter::set(&mut meta, "task", "12");
        body.push_str("\n参见 detail/02.md。\n");
        crate::frontmatter::write(&d, &meta, &body).unwrap();
        build_inner_quiet(cwd, &Schema::load(cwd).unwrap()).unwrap();
        assert_eq!(orphans_of(cwd), vec!["detail/03.md"]);
    }

    #[test]
    fn archive_packs_verifies_deletes_and_rebuilds() {
        let tmp = fixture();
        let cwd = tmp.path();
        run(
            cwd,
            &Schema::load(cwd).unwrap(),
            &OrphansArgs {
                series: None,
                json: false,
                archive: true,
            },
        )
        .unwrap();

        // The hot tree lost exactly the two orphans.
        assert!(!cwd.join(".w1mer/detail/02.md").exists());
        assert!(!cwd.join(".w1mer/detail/03.md").exists());
        assert!(cwd.join(".w1mer/detail/01.md").exists());

        // The cold archive exists, decodes, and holds exactly those two docs.
        let gc = cwd
            .join(".w1mer/archive")
            .join(format!("gc_{}.tar.zst", today_iso()));
        assert!(gc.exists(), "missing {}", gc.display());
        let file = std::fs::File::open(&gc).unwrap();
        let dec = zstd::stream::read::Decoder::new(file).unwrap();
        let mut ar = tar::Archive::new(dec);
        let names: BTreeSet<String> = ar
            .entries()
            .unwrap()
            .map(|e| e.unwrap().path().unwrap().to_string_lossy().to_string())
            .collect();
        let want: BTreeSet<String> = ["detail/02.md".to_string(), "detail/03.md".to_string()]
            .into_iter()
            .collect();
        assert_eq!(names, want);

        // The graph was rebuilt: only the surviving doc is a node.
        let graph: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(cwd.join(".w1mer/doc_graph.json")).unwrap(),
        )
        .unwrap();
        let paths: Vec<&str> = graph["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|n| n["kind"] == "doc")
            .map(|n| n["path"].as_str().unwrap())
            .collect();
        assert_eq!(paths, vec![".w1mer/detail/01.md"]);

        // The nested repo recorded the pack.
        let log = std::process::Command::new("git")
            .args(["log", "--format=%s"])
            .current_dir(cwd.join(".w1mer"))
            .output()
            .unwrap();
        assert!(String::from_utf8_lossy(&log.stdout).contains("orphans: archived 2 doc(s)"));
    }

    #[test]
    fn series_filter_restricts_the_list() {
        let tmp = fixture();
        let cwd = tmp.path();
        // The fixture's orphans are all detail docs; the run() filter keeps
        // exactly those, and an unknown series filters everything out.
        let orphans = compute(cwd, &Schema::load(cwd).unwrap()).unwrap();
        let detail: Vec<&str> = orphans
            .iter()
            .filter(|d| d.doc_type == "detail")
            .map(|d| d.rel.as_str())
            .collect();
        assert_eq!(detail, vec!["detail/02.md", "detail/03.md"]);
        let review: Vec<&str> = orphans
            .iter()
            .filter(|d| d.doc_type == "review")
            .map(|d| d.rel.as_str())
            .collect();
        assert!(review.is_empty());
    }
}
