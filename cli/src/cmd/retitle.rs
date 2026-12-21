//! `w1mer retitle`: migrate legacy series documents into the contract.
//!
//! Three violation kinds, three repairs, one all-or-nothing pass:
//!
//! - a document missing fields of the six-field frontmatter contract,
//! - a title over 80 characters or carrying process-noise words,
//! - a filename that still carries a slug instead of the pure id.
//!
//! `--check` lists the violations (exit 1 when any remain); `--apply`
//! completes the frontmatter (id/task/state by the `adopt` inference rules,
//! title translated from the slug when missing, `anchors` cold-started from
//! the body's code references), renames files to pure ids, rewrites every
//! reference by exact path string (ROADMAP and ROADMAP_ARCHIVE Doc cells
//! plus document bodies), rebuilds the doc graph and verifies zero
//! reference loss — one lost edge and the whole migration rolls back to the
//! pre-state.

use anyhow::{bail, Result};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use super::adopt::{id_from_name, infer_task};
use super::build::{build_inner_quiet, GRAPH_NAME};
use super::series::{collect_files, next_id, walk};
use crate::frontmatter;
use crate::schema::{Schema, TypeDef};
use crate::util::{today_iso, write_atomic, PLANNING_DIR};
use crate::wstore;

/// Process-noise words a title must not carry (extend this list freely).
const TITLE_NOISE: [&str; 11] = [
    "拆分卡",
    "探索卡",
    "方案卡",
    "状态卡",
    "收尾卡",
    "核验卡",
    "台账",
    "侦察",
    "定稿",
    "勘探",
    "总档",
];

/// Title length limit in characters (CJK-aware, matching `truncate_chars`).
const TITLE_MAX_CHARS: usize = 80;

pub struct RetitleArgs {
    /// Report violations and change nothing (the default).
    pub check: bool,
    /// Migrate instead of reporting.
    pub apply: bool,
    /// Machine-readable output.
    pub json: bool,
}

pub fn run(cwd: &Path, schema: &Schema, args: &RetitleArgs) -> Result<i32> {
    if args.check && args.apply {
        bail!("--check and --apply are mutually exclusive");
    }
    if args.apply {
        apply(cwd, schema, args.json)
    } else {
        check(cwd, schema, args.json)
    }
}

/// The ids a type already occupies (frontmatter-indexed docs plus statics).
fn existing_ids(cwd: &Path, tdef: &TypeDef) -> Result<Vec<String>> {
    let mut ids: Vec<String> = collect_files(cwd, tdef)?.keys().cloned().collect();
    ids.extend(tdef.static_items.iter().cloned());
    Ok(ids)
}

/// The id a document carries after migration: the frontmatter id when there
/// is one, else the `adopt` filename inference, else (for a `{domain}`-style
/// template) the stem itself, else a fresh sequence id.
fn resolve_id(
    tdef: &TypeDef,
    meta: &frontmatter::Meta,
    stem: &str,
    existing: &[String],
) -> Result<String> {
    if let Some(id) = frontmatter::get(meta, "id") {
        return Ok(id.to_string());
    }
    if let Some(id) = id_from_name(tdef, None, stem) {
        return Ok(id);
    }
    // A `{domain}` template has no sequence to fall back on: the file name
    // is the domain id (the `results` shape, e.g. `ARCH.md`).
    if tdef.id.contains("{domain}") && !stem.is_empty() && stem.is_ascii() {
        return Ok(stem.to_string());
    }
    let nid = next_id(tdef, None, None, existing);
    if nid.contains('{') {
        bail!("id template {:?} did not resolve for '{stem}.md'", tdef.id);
    }
    Ok(nid)
}

/// The canonical pure-id filename: the type's pattern with the slug dropped,
/// so `{id}.md` stays and `{id}_{slug}.md` collapses to `<id>.md` (an id
/// carrying dots keeps them: `153.2_{slug}.md` → `153.2.md`).
fn pure_name(tdef: &TypeDef, id: &str) -> String {
    let mut s = tdef
        .file_pattern()
        .replace("{id}", id)
        .replace("{slug}", "");
    // The dropped slug can leave separator runs behind (`<id>_.md`).
    while s.contains("__") {
        s = s.replace("__", "_");
    }
    s.replace("_.", ".")
}

/// The `.w1mer/`-relative path of a document (graph key form).
fn rel_of(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

fn collapse_spaces(s: &str) -> String {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let re = RE.get_or_init(|| regex::Regex::new(r"[ \t]+").unwrap());
    re.replace_all(s, " ").to_string()
}

/// Drop the noise words from a title and collapse the resulting whitespace.
fn strip_noise(title: &str) -> String {
    let mut t = title.to_string();
    for w in TITLE_NOISE {
        t = t.replace(w, " ");
    }
    collapse_spaces(&t).trim().to_string()
}

/// Translate a legacy filename slug into a title: underscores become spaces,
/// noise words drop out.
fn title_from_slug(stem: &str) -> String {
    strip_noise(&stem.replace('_', " "))
}

/// The repaired title: strip noise, fall back to the slug when nothing
/// survives, truncate to the character limit.
fn fix_title(raw: Option<&str>, stem: &str) -> String {
    let t = strip_noise(raw.unwrap_or(""));
    let t = if t.is_empty() {
        title_from_slug(stem)
    } else {
        t
    };
    if t.chars().count() > TITLE_MAX_CHARS {
        t.chars().take(TITLE_MAX_CHARS).collect()
    } else {
        t
    }
}

// ---------------------------------------------------------------------------
// --check
// ---------------------------------------------------------------------------

#[derive(Debug)]
struct DocViolation {
    path: String,
    kinds: Vec<(&'static str, String)>,
}

#[derive(Debug)]
struct CheckReport {
    docs: Vec<DocViolation>,
    frontmatter: usize,
    title: usize,
    slug: usize,
}

fn check_scan(cwd: &Path, schema: &Schema) -> Result<CheckReport> {
    let mut docs = Vec::new();
    let (mut n_frontmatter, mut n_title, mut n_slug) = (0usize, 0usize, 0usize);
    for (tname, tdef) in schema.ordered_types() {
        if tname == "task" {
            continue;
        }
        let mut existing = existing_ids(cwd, tdef)?;
        let mut paths = Vec::new();
        walk(
            &cwd.join(PLANNING_DIR).join(&tdef.dir),
            tdef.recursive,
            &mut paths,
        )?;
        for p in &paths {
            let rel = rel_of(&cwd.join(PLANNING_DIR), p);
            let meta = frontmatter::read_meta(p)?;
            let mut kinds: Vec<(&'static str, String)> = Vec::new();

            let missing: Vec<&str> = frontmatter::CONTRACT
                .iter()
                .copied()
                .filter(|f| frontmatter::get(&meta, f).is_none())
                .collect();
            if !missing.is_empty() {
                kinds.push(("frontmatter", missing.join(", ")));
                n_frontmatter += 1;
            }

            if let Some(t) = frontmatter::get(&meta, "title") {
                let n = t.chars().count();
                if n > TITLE_MAX_CHARS {
                    kinds.push(("title", format!("over {TITLE_MAX_CHARS} chars ({n})")));
                    n_title += 1;
                }
                let noise: Vec<&str> = TITLE_NOISE
                    .iter()
                    .copied()
                    .filter(|w| t.contains(w))
                    .collect();
                if !noise.is_empty() {
                    kinds.push(("title", format!("noise words: {}", noise.join("、"))));
                    n_title += 1;
                }
            }

            let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("");
            let nid = resolve_id(tdef, &meta, stem, &existing)?;
            if !existing.contains(&nid) {
                existing.push(nid.clone());
            }
            let want = pure_name(tdef, &nid);
            if p.file_name().and_then(|n| n.to_str()) != Some(want.as_str()) {
                kinds.push(("slug", format!("want {want}")));
                n_slug += 1;
            }

            if !kinds.is_empty() {
                docs.push(DocViolation { path: rel, kinds });
            }
        }
    }
    Ok(CheckReport {
        docs,
        frontmatter: n_frontmatter,
        title: n_title,
        slug: n_slug,
    })
}

fn check(cwd: &Path, schema: &Schema, json: bool) -> Result<i32> {
    let report = check_scan(cwd, schema)?;
    if json {
        let out = serde_json::json!({
            "docs": report.docs.iter().map(|d| serde_json::json!({
                "path": d.path,
                "violations": d.kinds.iter().map(|(k, v)| serde_json::json!({"kind": k, "detail": v})).collect::<Vec<_>>(),
            })).collect::<Vec<_>>(),
            "summary": {
                "docs_with_violations": report.docs.len(),
                "frontmatter": report.frontmatter,
                "title": report.title,
                "slug": report.slug,
            },
        });
        println!("{}", serde_json::to_string_pretty(&out)?);
    } else if report.docs.is_empty() {
        println!("retitle check: no violations");
    } else {
        for d in &report.docs {
            let detail = d
                .kinds
                .iter()
                .map(|(k, v)| format!("{k}: {v}"))
                .collect::<Vec<_>>()
                .join("; ");
            println!("{}: {detail}", d.path);
        }
        println!(
            "retitle check: {} doc(s) with violations (frontmatter {}, title {}, slug {})",
            report.docs.len(),
            report.frontmatter,
            report.title,
            report.slug
        );
    }
    Ok(if report.docs.is_empty() { 0 } else { 1 })
}

// ---------------------------------------------------------------------------
// --apply
// ---------------------------------------------------------------------------

/// One document's migration plan, computed before anything is written.
struct Planned {
    src: PathBuf,
    dst: PathBuf,
    old_rel: String,
    new_rel: String,
    /// The canonical pre-migration text (parse-render of the original file).
    orig_text: String,
    /// The migrated frontmatter and the (not yet rewritten) body.
    meta: frontmatter::Meta,
    body: String,
    /// Filled in pass two: frontmatter + rewritten body, ready to write.
    rendered: String,
    renamed: bool,
    title_fixed: bool,
    frontmatter_fixed: bool,
}

/// A file's pre-migration content; `None` marks a path that did not exist.
#[derive(Clone)]
struct Snapshot {
    path: PathBuf,
    bytes: Option<Vec<u8>>,
}

fn snapshot(path: &Path) -> Snapshot {
    Snapshot {
        path: path.to_path_buf(),
        bytes: std::fs::read(path).ok(),
    }
}

/// Undo the commit phase byte-for-byte: existing files get their old bytes
/// back, files the migration created are removed.
fn restore(snaps: &[Snapshot]) -> Result<()> {
    for s in snaps {
        match &s.bytes {
            Some(b) => {
                if let Some(parent) = s.path.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                std::fs::write(&s.path, b)?;
            }
            None => {
                if s.path.exists() {
                    std::fs::remove_file(&s.path)?;
                }
            }
        }
    }
    Ok(())
}

/// A normalized graph edge: `(via, from identity, to identity)`.
type Edge = (String, String, String);

/// The graph's endpoint identities: edges normalized with doc endpoints
/// keyed by `type:id` (paths change during migration, identities do not),
/// plus the set of doc identities the edges referenced.
fn graph_identities(cwd: &Path) -> Result<(BTreeSet<Edge>, BTreeSet<String>)> {
    let path = cwd.join(PLANNING_DIR).join(GRAPH_NAME);
    let text = std::fs::read_to_string(&path)?;
    let graph: serde_json::Value = serde_json::from_str(&text)?;
    let mut by_rel: BTreeMap<String, String> = BTreeMap::new();
    for node in graph["nodes"].as_array().into_iter().flatten() {
        if node["kind"] != "doc" {
            continue;
        }
        let rel = node["path"]
            .as_str()
            .unwrap_or("")
            .trim_start_matches(&format!("{PLANNING_DIR}/"))
            .to_string();
        by_rel.insert(
            rel,
            format!(
                "{}:{}",
                node["type"].as_str().unwrap_or(""),
                node["id"].as_str().unwrap_or("")
            ),
        );
    }
    let norm = |end: &str| -> String {
        match end.split_once(':') {
            Some(("doc", rel)) => by_rel
                .get(rel)
                .map(|id| format!("doc:{id}"))
                .unwrap_or_else(|| format!("doc:?{rel}")),
            Some(("task", id)) => format!("task:{id}"),
            _ => end.to_string(),
        }
    };
    let mut edges = BTreeSet::new();
    let mut doc_ids = BTreeSet::new();
    for e in graph["edges"].as_array().into_iter().flatten() {
        let from = norm(e["from"].as_str().unwrap_or(""));
        let to = norm(e["to"].as_str().unwrap_or(""));
        if let Some(id) = from.strip_prefix("doc:") {
            doc_ids.insert(id.to_string());
        }
        if let Some(id) = to.strip_prefix("doc:") {
            doc_ids.insert(id.to_string());
        }
        edges.insert((e["via"].as_str().unwrap_or("").to_string(), from, to));
    }
    Ok((edges, doc_ids))
}

fn apply(cwd: &Path, schema: &Schema, json: bool) -> Result<i32> {
    let _guard = crate::state::lock(cwd)?;
    let root = cwd.join(PLANNING_DIR);

    // The pre-state graph: every edge and referenced doc must survive.
    build_inner_quiet(cwd, schema)?;
    let (pre_edges, pre_docs) = graph_identities(cwd)?;

    // Pass one: plan every document (id, title, state, task, anchors).
    let mut plans: Vec<Planned> = Vec::new();
    let mut planned_dst: BTreeMap<String, String> = BTreeMap::new();
    for (tname, tdef) in schema.ordered_types() {
        if tname == "task" {
            continue;
        }
        let mut existing = existing_ids(cwd, tdef)?;
        let mut paths = Vec::new();
        walk(&root.join(&tdef.dir), tdef.recursive, &mut paths)?;
        for src in &paths {
            let raw = std::fs::read_to_string(src)?;
            let (orig_meta, orig_body) = frontmatter::parse(&raw);
            let mut meta = orig_meta.clone();
            let stem = src.file_stem().and_then(|s| s.to_str()).unwrap_or("");
            let nid = resolve_id(tdef, &meta, stem, &existing)?;
            if !existing.contains(&nid) {
                existing.push(nid.clone());
            }

            let title = fix_title(frontmatter::get(&meta, "title"), stem);
            let title_fixed = frontmatter::get(&meta, "title") != Some(title.as_str());
            frontmatter::set(&mut meta, "title", &title);

            // The adopt state rule: an existing state survives when the type
            // accepts it, anything else resets to the first state.
            let state = frontmatter::get(&meta, "state")
                .filter(|s| tdef.states.is_empty() || tdef.states.iter().any(|x| x == s))
                .unwrap_or_else(|| tdef.first_state())
                .to_string();
            frontmatter::set(&mut meta, "state", &state);
            frontmatter::set(&mut meta, "id", &nid);

            // Task attribution as in `adopt`: fill only what is missing,
            // from the ROADMAP Doc cells that resolve to this file.
            if frontmatter::get(&meta, "task").unwrap_or("").is_empty() {
                if let Some(task) = infer_task(cwd, schema, &[src.as_path()]) {
                    frontmatter::set(&mut meta, "task", &task);
                }
            }

            // Cold-start anchors: a missing or empty `anchors` field is
            // filled from the body's `crates/...rs` paths; an existing value
            // never changes, and a doc without extractable anchors stays
            // empty. The verification date is stamped with the assignment.
            if frontmatter::get(&meta, "anchors").unwrap_or("").is_empty() {
                let anchors = extract_anchors(&orig_body);
                if !anchors.is_empty() {
                    frontmatter::set(&mut meta, "anchors", &anchors.join(","));
                    if frontmatter::get(&meta, "verified_at")
                        .unwrap_or("")
                        .is_empty()
                    {
                        frontmatter::set(&mut meta, "verified_at", &today_iso());
                    }
                }
            }

            let task_val = frontmatter::get(&meta, "task").unwrap_or("").to_string();
            frontmatter::complete_contract(&mut meta, |key| match key {
                "id" => nid.clone(),
                "task" => task_val.clone(),
                "state" => state.clone(),
                "title" => title.clone(),
                _ => String::new(),
            });
            let frontmatter_fixed = meta != orig_meta;

            let dst = root.join(&tdef.dir).join(pure_name(tdef, &nid));
            let new_rel = format!("{}/{}", tdef.dir, pure_name(tdef, &nid));
            let old_rel = rel_of(&root, src);
            if let Some(other) = planned_dst.get(&new_rel) {
                bail!("id collision: {other} and {old_rel} both plan {new_rel}");
            }
            planned_dst.insert(new_rel.clone(), old_rel.clone());

            plans.push(Planned {
                src: src.clone(),
                dst: dst.clone(),
                old_rel,
                new_rel,
                orig_text: frontmatter::render(&orig_meta, &orig_body),
                meta,
                body: orig_body,
                rendered: String::new(),
                renamed: dst != *src,
                title_fixed,
                frontmatter_fixed,
            });
        }
    }

    // Pass two: rewrite references by exact path string. Every form of an
    // old path maps to the new one; longest forms first so a nested path is
    // never half-replaced by a shorter key.
    let mut reps: Vec<(String, String)> = Vec::new();
    for pl in &plans {
        if !pl.renamed {
            continue;
        }
        reps.push((
            format!("{PLANNING_DIR}/{}", pl.old_rel),
            format!("{PLANNING_DIR}/{}", pl.new_rel),
        ));
        reps.push((pl.old_rel.clone(), pl.new_rel.clone()));
        let old_base = pl
            .old_rel
            .rsplit('/')
            .next()
            .unwrap_or(&pl.old_rel)
            .to_string();
        let new_base = pl
            .new_rel
            .rsplit('/')
            .next()
            .unwrap_or(&pl.new_rel)
            .to_string();
        reps.push((old_base, new_base));
    }
    reps.sort_by_key(|a| std::cmp::Reverse(a.0.len()));
    let rewrite = |text: &str| -> String {
        let mut t = text.to_string();
        for (old, new) in &reps {
            t = t.replace(old, new);
        }
        t
    };

    for pl in plans.iter_mut() {
        pl.body = rewrite(&pl.body);
        pl.rendered = frontmatter::render(&pl.meta, &pl.body);
    }

    // tasks/ and tasks_archive/: the `doc` fields (and any prose in body)
    // carry the old paths; the same exact-string rewrite covers every task
    // file. The Markdown views are regenerated by `roadmap export`.
    let mut road_texts: Vec<(PathBuf, String)> = Vec::new();
    for troot in [root.join("tasks"), root.join("tasks_archive")] {
        for f in crate::tasks::walk_files(&troot)? {
            let text = std::fs::read_to_string(&f.path)?;
            let new = rewrite(&text);
            if new != text {
                road_texts.push((f.path, new));
            }
        }
    }

    let changed: Vec<&Planned> = plans
        .iter()
        .filter(|p| p.renamed || p.rendered != p.orig_text)
        .collect();
    if changed.is_empty() && road_texts.is_empty() {
        println!("retitle apply: nothing to do");
        return Ok(0);
    }

    // Snapshots for the all-or-nothing rollback: every file the commit phase
    // touches, plus the graph the verification rebuilds.
    let mut snaps: Vec<Snapshot> = Vec::new();
    for pl in &changed {
        snaps.push(snapshot(&pl.dst));
        snaps.push(snapshot(&pl.src));
    }
    for (path, _) in &road_texts {
        snaps.push(snapshot(path));
    }
    snaps.push(snapshot(&root.join(GRAPH_NAME)));

    // Commit phase: write, rename, rewrite, rebuild.
    let mut renamed = 0usize;
    let mut fm_fixed = 0usize;
    let mut title_fixed = 0usize;
    let mut touched: Vec<PathBuf> = Vec::new();
    for pl in &changed {
        write_atomic(&pl.dst, &pl.rendered)?;
        touched.push(pl.dst.clone());
        if pl.renamed {
            std::fs::remove_file(&pl.src)?;
            touched.push(pl.src.clone());
            renamed += 1;
        }
        if pl.frontmatter_fixed {
            fm_fixed += 1;
        }
        if pl.title_fixed {
            title_fixed += 1;
        }
    }
    for (path, text) in &road_texts {
        write_atomic(path, text)?;
        touched.push(path.clone());
    }
    build_inner_quiet(cwd, schema)?;
    touched.push(root.join(GRAPH_NAME));

    // Verification: every pre-migration edge and referenced doc must still
    // exist under the new identities. One loss rolls the whole migration back.
    let (post_edges, post_docs) = graph_identities(cwd)?;
    let lost: Vec<&(String, String, String)> = pre_edges
        .iter()
        .filter(|e| !post_edges.contains(e))
        .collect();
    let missing_docs: Vec<&String> = pre_docs
        .iter()
        .filter(|d| !post_docs.contains(*d))
        .collect();
    if !lost.is_empty() || !missing_docs.is_empty() {
        restore(&snaps)?;
        build_inner_quiet(cwd, schema)?;
        bail!(
            "reference loss: {} edge(s), {} doc(s); migration rolled back (e.g. {:?})",
            lost.len(),
            missing_docs.len(),
            lost.first().map(|e| e.2.clone())
        );
    }

    if !json {
        for pl in &changed {
            if pl.renamed {
                println!(
                    "renamed {} -> {}{}",
                    pl.old_rel,
                    pl.new_rel,
                    if pl.frontmatter_fixed {
                        "  (frontmatter)"
                    } else {
                        ""
                    }
                );
            }
        }
        for (path, _) in &road_texts {
            println!("rewrote refs in {}", rel_of(&root, path));
        }
        println!(
            "retitle apply: {} renamed, {} frontmatter fixed, {} titles fixed, graph verified ({} -> {} edges, 0 lost)",
            renamed,
            fm_fixed,
            title_fixed,
            pre_edges.len(),
            post_edges.len()
        );
    } else {
        let out = serde_json::json!({
            "renamed": renamed,
            "frontmatter_fixed": fm_fixed,
            "title_fixed": title_fixed,
            "ref_files": road_texts.iter().map(|(p, _)| rel_of(&root, p)).collect::<Vec<_>>(),
            "graph": {
                "edges_before": pre_edges.len(),
                "edges_after": post_edges.len(),
                "lost": lost.len() + missing_docs.len(),
            },
        });
        println!("{}", serde_json::to_string_pretty(&out)?);
    }
    wstore::commit_paths(
        cwd,
        &format!("retitle: {renamed} doc(s) migrated"),
        &touched,
    );
    Ok(0)
}

// ---------------------------------------------------------------------------
// Cold-start anchors (code references in the body)
// ---------------------------------------------------------------------------

/// Code anchors for a cold-start document: the `crates/...*.rs` paths the
/// body mentions. Steps:
///
/// - take each path reference, dropping a `:line` suffix (lines drift);
/// - when a backticked identifier precedes the path on the same line and
///   looks like a symbol, carry it as `path:symbol`; otherwise the path
///   alone is the anchor;
/// - de-duplicate in order of appearance.
fn extract_anchors(body: &str) -> Vec<String> {
    static PATH_RE: OnceLock<regex::Regex> = OnceLock::new();
    static TICK_RE: OnceLock<regex::Regex> = OnceLock::new();
    static SYM_RE: OnceLock<regex::Regex> = OnceLock::new();
    let path_re =
        PATH_RE.get_or_init(|| regex::Regex::new(r"crates/[\w./-]+\.rs(?::\d+)?").unwrap());
    let tick_re = TICK_RE.get_or_init(|| regex::Regex::new(r"`([^`\n]+)`").unwrap());
    let sym_re = SYM_RE.get_or_init(|| regex::Regex::new(r"^[A-Za-z_][\w:]*$").unwrap());

    let mut out: Vec<String> = Vec::new();
    for line in body.lines() {
        for caps in path_re.captures_iter(line) {
            let m = caps.get(0).unwrap();
            let path = m.as_str().split(':').next().unwrap_or(m.as_str());
            let symbol = tick_re
                .captures_iter(line)
                .filter_map(|c| c.get(1))
                .filter(|t| t.end() <= m.start())
                .map(|t| t.as_str().trim())
                .filter(|t| sym_re.is_match(t))
                .last();
            let anchor = match symbol {
                Some(s) => format!("{path}:{s}"),
                None => path.to_string(),
            };
            if !out.contains(&anchor) {
                out.push(anchor);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cmd::roadmap_cmds::{run_set_task, SetTaskArgs};

    fn scaffold() -> tempfile::TempDir {
        let tmp = tempfile::tempdir().unwrap();
        crate::cmd::init::run(tmp.path()).unwrap();
        tmp
    }

    fn write_doc(cwd: &Path, rel: &str, text: &str) {
        let path = cwd.join(PLANNING_DIR).join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn read_doc(cwd: &Path, rel: &str) -> (frontmatter::Meta, String) {
        frontmatter::read(&cwd.join(PLANNING_DIR).join(rel)).unwrap()
    }

    fn run_apply(cwd: &Path) {
        let schema = Schema::load(cwd).unwrap();
        run(
            cwd,
            &schema,
            &RetitleArgs {
                check: false,
                apply: true,
                json: false,
            },
        )
        .unwrap();
    }

    #[test]
    fn apply_migrates_files_frontmatter_refs_and_graph() {
        let tmp = scaffold();
        let cwd = tmp.path();
        // A legacy detail doc: no frontmatter, Chinese slug in the name, and
        // body cross-references to two more legacy docs.
        write_doc(
            cwd,
            "detail/1336_test262_方向根因分析.md",
            "# test262 方向根因\n\n参见 detail/204_多_case_词法.md 与 review/R_204_词法.md\n",
        );
        write_doc(
            cwd,
            "detail/204_多_case_词法.md",
            "# 多 case 词法\n\n无互引\n",
        );
        write_doc(cwd, "review/R_204_词法.md", "# R 204 词法\n");
        // A dotted task id keeps its dots in the pure name.
        write_doc(
            cwd,
            "detail/153.2_子任务卡.md",
            "---\nid: 153.2\ntitle: 子任务\nstate: active\n---\n# z\n",
        );
        // Tasks point their doc fields at the legacy paths; an archived
        // task carries the old detail path too.
        let schema = Schema::load(cwd).unwrap();
        run_set_task(
            cwd,
            &schema,
            &SetTaskArgs {
                id: "12",
                state: None,
                effect: None,
                section: None,
                register_if_missing: true,
                title: Some("test262 修复"),
                doc: Some("detail/1336_test262_方向根因分析.md"),
                auto_close: true,
                goal: None,
                acceptance: Vec::new(),
            },
        )
        .unwrap();
        run_set_task(
            cwd,
            &Schema::load(cwd).unwrap(),
            &SetTaskArgs {
                id: "204",
                state: None,
                effect: None,
                section: None,
                register_if_missing: true,
                title: Some("多 case 词法"),
                doc: Some("review/R_204_词法.md"),
                auto_close: true,
                goal: None,
                acceptance: Vec::new(),
            },
        )
        .unwrap();
        // An archived task tree carries the old detail path too.
        let arch_dir = cwd.join(".w1mer/tasks_archive/11");
        std::fs::create_dir_all(&arch_dir).unwrap();
        std::fs::write(
            arch_dir.join("task.toml"),
            "id = \"11\"\nstate = \"done\"\nsection = \"bug\"\ndefer = 0\ntitle = \"旧任务\"\neffect = \"\"\nbody = \"\"\ndoc = \"detail/1336_test262_方向根因分析.md\"\n",
        )
        .unwrap();

        run_apply(cwd);

        // Pure-id filenames; the slugs left the names.
        assert!(cwd.join(".w1mer/detail/1336.md").exists());
        assert!(cwd.join(".w1mer/detail/204.md").exists());
        assert!(cwd.join(".w1mer/detail/153.2.md").exists());
        assert!(cwd.join(".w1mer/review/R_204.md").exists());
        assert!(!cwd
            .join(".w1mer/detail/1336_test262_方向根因分析.md")
            .exists());

        // Frontmatter: id/task/state by the adopt rules, title from the slug.
        let (meta, _) = read_doc(cwd, "detail/1336.md");
        assert_eq!(frontmatter::get(&meta, "id"), Some("1336"));
        assert_eq!(frontmatter::get(&meta, "task"), Some("12"));
        assert_eq!(frontmatter::get(&meta, "state"), Some("active"));
        assert_eq!(
            frontmatter::get(&meta, "title"),
            Some("1336 test262 方向根因分析")
        );
        for field in frontmatter::CONTRACT {
            assert!(frontmatter::get(&meta, field).is_some(), "missing {field}");
        }
        let (meta, _) = read_doc(cwd, "review/R_204.md");
        assert_eq!(frontmatter::get(&meta, "id"), Some("R_204"));
        assert_eq!(frontmatter::get(&meta, "task"), Some("204"));
        assert_eq!(frontmatter::get(&meta, "state"), Some("pending"));

        // Both reference sites carry the new paths: the live task tree and
        // the archived task tree.
        let t12 = std::fs::read_to_string(cwd.join(".w1mer/tasks/12/task.toml")).unwrap();
        assert!(t12.contains("detail/1336.md"), "{t12}");
        assert!(!t12.contains("1336_test262"), "{t12}");
        let t204 = std::fs::read_to_string(cwd.join(".w1mer/tasks/204/task.toml")).unwrap();
        assert!(t204.contains("review/R_204.md"), "{t204}");
        let arch = std::fs::read_to_string(cwd.join(".w1mer/tasks_archive/11/task.toml")).unwrap();
        assert!(arch.contains("detail/1336.md"), "{arch}");
        let (_, body) = read_doc(cwd, "detail/1336.md");
        assert!(body.contains("detail/204.md"), "{body}");
        assert!(body.contains("review/R_204.md"), "{body}");
        assert!(!body.contains("多_case_词法.md"), "{body}");

        // The graph resolved the rewritten references.
        let graph: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(cwd.join(".w1mer/doc_graph.json")).unwrap(),
        )
        .unwrap();
        let edge_list = graph["edges"].as_array().unwrap();
        let has = |via: &str, from: &str, to: &str| {
            edge_list
                .iter()
                .any(|e| e["via"] == via && e["from"] == from && e["to"] == to)
        };
        assert!(has("roadmap_doc", "doc:detail/1336.md", "task:12"));
        assert!(has("roadmap_doc", "doc:review/R_204.md", "task:204"));
        assert!(has("frontmatter_task", "doc:review/R_204.md", "task:204"));
        assert!(has("body_ref", "doc:detail/1336.md", "doc:detail/204.md"));

        // A migrated project checks clean.
        let schema = Schema::load(cwd).unwrap();
        assert_eq!(
            run(
                cwd,
                &schema,
                &RetitleArgs {
                    check: true,
                    apply: false,
                    json: false
                }
            )
            .unwrap(),
            0
        );

        // Applying again is a no-op: names, frontmatter and refs stay put.
        let before = std::fs::read(cwd.join(".w1mer/detail/1336.md")).unwrap();
        run_apply(cwd);
        assert_eq!(
            before,
            std::fs::read(cwd.join(".w1mer/detail/1336.md")).unwrap()
        );
    }

    #[test]
    fn check_scan_reports_the_three_violation_kinds() {
        let tmp = scaffold();
        let cwd = tmp.path();
        // Missing contract fields + noisy title + slug name, in one legacy doc.
        write_doc(
            cwd,
            "detail/1336_探索卡_方向根因.md",
            "---\nid: 1336\ntitle: 方向根因探索卡与侦察台账定稿\n---\n# x\n",
        );
        // A pure-id-named doc with an over-limit title and a full contract.
        let long_title = "根因".repeat(60);
        write_doc(
            cwd,
            "detail/77.md",
            &format!(
                "---\nid: '77'\ntitle: {long_title}\nstate: active\ntask: ''\nanchors: ''\nverified_at: ''\n---\n# y\n"
            ),
        );
        let schema = Schema::load(cwd).unwrap();
        let report = check_scan(cwd, &schema).unwrap();
        assert_eq!(report.docs.len(), 2);
        assert_eq!(report.frontmatter, 1); // the first doc misses four fields
        assert_eq!(report.title, 2); // noise words + the over-limit title
        assert_eq!(report.slug, 1); // only the first doc carries a slug name

        let first = &report.docs[0];
        let kinds: Vec<&str> = first.kinds.iter().map(|(k, _)| *k).collect();
        assert_eq!(kinds, vec!["frontmatter", "title", "slug"]);

        // After the migration the same scan is clean.
        run_apply(cwd);
        let schema = Schema::load(cwd).unwrap();
        let report = check_scan(cwd, &schema).unwrap();
        assert!(report.docs.is_empty(), "{:?}", report.docs);
    }

    #[test]
    fn titles_are_fixed_noise_stripped_and_truncated() {
        assert_eq!(fix_title(Some("施工定稿与侦察台账"), "x"), "施工 与");
        assert_eq!(fix_title(None, "1336_方向根因_探索卡"), "1336 方向根因");
        let long = "根".repeat(100);
        assert_eq!(fix_title(Some(&long), "x").chars().count(), TITLE_MAX_CHARS);
        // An all-noise title falls back to the slug translation.
        assert_eq!(
            fix_title(Some("侦察台账"), "204_多_case_词法"),
            "204 多 case 词法"
        );
    }

    #[test]
    fn pure_names_collapse_the_slug_pattern() {
        let schema = Schema::load(scaffold().path()).unwrap();
        let detail = schema.type_def("detail").unwrap();
        assert_eq!(pure_name(detail, "1336"), "1336.md");
        // An id carrying dots keeps them; the dropped slug leaves no seam.
        assert_eq!(pure_name(detail, "153.2"), "153.2.md");
        let custom = TypeDef {
            dir: "detail".into(),
            id: "{seq:02}".into(),
            file: Some("{id}_{slug}.md".into()),
            ..Default::default()
        };
        assert_eq!(pure_name(&custom, "R_08_1"), "R_08_1.md");
    }

    #[test]
    fn anchors_drop_line_numbers_and_take_backtick_symbols() {
        // No backtick context: the pure paths, line numbers dropped.
        let body =
            "见 crates/oxide_vm/src/vm/mod.rs:1362 与 crates/oxide_emit/src/compile_ctx.rs。\n";
        assert_eq!(
            extract_anchors(body),
            vec![
                "crates/oxide_vm/src/vm/mod.rs".to_string(),
                "crates/oxide_emit/src/compile_ctx.rs".to_string()
            ]
        );
        // A backticked identifier before the path on the same line is the
        // symbol; later backticks and prose spans do not leak in.
        let body = "`Vm::run` 在 crates/oxide_vm/src/vm/mod.rs:1362 分派，见 `foo bar`。\n";
        assert_eq!(
            extract_anchors(body),
            vec!["crates/oxide_vm/src/vm/mod.rs:Vm::run".to_string()]
        );
        // Duplicates collapse; non-crates paths never anchor.
        let body = "crates/a.rs 与 crates/a.rs:99，还有 src/b.rs:1。\n";
        assert_eq!(extract_anchors(body), vec!["crates/a.rs".to_string()]);
    }

    #[test]
    fn apply_stamps_cold_start_anchors_once() {
        let tmp = scaffold();
        let cwd = tmp.path();
        // A legacy doc whose body carries two code paths.
        write_doc(
            cwd,
            "detail/1336_方向根因.md",
            "# 根因\n\n分派点在 crates/oxide_vm/src/vm/mod.rs:1362，\n上下文见 crates/oxide_emit/src/compile_ctx.rs。\n",
        );
        // A doc without any code reference: anchors stay empty.
        write_doc(cwd, "detail/204_词法.md", "# 词法\n\n无代码引用。\n");

        run_apply(cwd);

        let (meta, _) = read_doc(cwd, "detail/1336.md");
        assert_eq!(
            frontmatter::get(&meta, "anchors"),
            Some("crates/oxide_vm/src/vm/mod.rs,crates/oxide_emit/src/compile_ctx.rs")
        );
        assert_eq!(
            frontmatter::get(&meta, "verified_at"),
            Some(today_iso().as_str())
        );
        let (meta, _) = read_doc(cwd, "detail/204.md");
        assert_eq!(frontmatter::get(&meta, "anchors"), Some(""));

        // A second apply never overwrites existing anchors or the date.
        let path = cwd.join(".w1mer/detail/1336.md");
        let (mut meta, body) = frontmatter::read(&path).unwrap();
        frontmatter::set(&mut meta, "anchors", "crates/kept.rs:keep");
        frontmatter::set(&mut meta, "verified_at", "2020-01-01");
        frontmatter::write(&path, &meta, &body).unwrap();
        run_apply(cwd);
        let (meta, _) = frontmatter::read(&path).unwrap();
        assert_eq!(
            frontmatter::get(&meta, "anchors"),
            Some("crates/kept.rs:keep")
        );
        assert_eq!(frontmatter::get(&meta, "verified_at"), Some("2020-01-01"));
    }
}
