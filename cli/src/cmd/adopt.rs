//! `adopt`: bring hand-written documents into a type's canonical series.

use anyhow::{bail, Result};
use std::path::{Path, PathBuf};

use super::build::{build_inner, GRAPH_NAME};
use super::series::{collect_files, next_id, valid_state, walk};
use crate::frontmatter;
use crate::schema::{Schema, TypeDef};
use crate::util::{slugify, PLANNING_DIR};
use crate::wstore;

pub struct AdoptArgs<'a> {
    pub kind: &'a str,
    pub path: &'a str,
    pub title: Option<&'a str>,
    pub slug: Option<&'a str>,
    pub task: Option<&'a str>,
    pub domain: Option<&'a str>,
    pub state: Option<&'a str>,
    pub dry_run: bool,
    pub no_build: bool,
    /// Adopt every unindexed `*.md` under the given directory.
    pub all: bool,
    /// Adopt files that ROADMAP Doc cells point at (they would stop resolving).
    pub include_referenced: bool,
}

/// Regex for ids this type considers canonical (`{seq:02}` → `^\d{2}$`).
fn canonical_id_re(tdef: &TypeDef, domain: Option<&str>) -> Option<regex::Regex> {
    static SEQ_RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let seq_re = SEQ_RE.get_or_init(|| regex::Regex::new(r"\{seq:(\d+)\}").unwrap());
    let mut pat = tdef.id.clone();
    if let Some(d) = domain {
        pat = pat.replace("{domain}", d);
    }
    pat = seq_re
        .replace_all(&pat, |c: &regex::Captures| {
            let width: usize = c[1].parse().unwrap_or(1);
            "\\d".repeat(width)
        })
        .to_string();
    pat = pat.replace("{roadmap}", r"[\d_]+");
    if pat.contains('{') {
        return None;
    }
    regex::Regex::new(&format!("^{pat}$")).ok()
}

/// Title precedence: explicit flag, frontmatter, first H1, source filename.
fn derive_title(
    meta: &frontmatter::Meta,
    body: &str,
    src: &Path,
    explicit: Option<&str>,
) -> String {
    explicit
        .map(str::to_string)
        .or_else(|| frontmatter::get(meta, "title").map(str::to_string))
        .or_else(|| {
            body.lines()
                .find_map(|l| l.strip_prefix("# ").map(|s| s.trim().to_string()))
        })
        .unwrap_or_else(|| {
            src.file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("doc")
                .to_string()
        })
}

/// Id derived from a legacy filename: the longest `_`-joined token prefix
/// matching the type's canonical id pattern (`R_08_1_复审` → `R_08_1`,
/// `B107_next_steps` → `B107`); without a matching pattern, the leading
/// id-like token (`1336_测试标题` → `1336`, `PERF_array_01` → whole stem).
/// `None` when the stem carries no id at all (`card`, `next_bug`).
pub(crate) fn id_from_name(tdef: &TypeDef, domain: Option<&str>, stem: &str) -> Option<String> {
    let tokens: Vec<&str> = stem.split('_').collect();
    if let Some(re) = canonical_id_re(tdef, domain) {
        for n in (1..=tokens.len()).rev() {
            let cand = tokens[..n].join("_");
            if !cand.contains('{') && re.is_match(&cand) {
                return Some(cand);
            }
        }
    }
    // The first token is the id when it looks like one: ASCII and carrying a
    // digit, as `1336` or `B107` do. Prose slugs (`card`) are not ids.
    let first = *tokens.first()?;
    if !first.is_empty() && first.is_ascii() && first.chars().any(|c| c.is_ascii_digit()) {
        return Some(first.to_string());
    }
    // No single token works: a pure-id name (`PERF_array_01.md`) keeps the
    // whole stem when it is ASCII and carries a digit.
    if !stem.is_empty() && stem.is_ascii() && stem.chars().any(|c| c.is_ascii_digit()) {
        return Some(stem.to_string());
    }
    None
}

/// The id of the task whose `doc` field resolves to one of `paths`.
/// `tasks_archive/` is not scanned: archived tasks are not edge sources.
pub(crate) fn infer_task(cwd: &Path, schema: &Schema, paths: &[&Path]) -> Option<String> {
    let hits: Vec<PathBuf> = paths.iter().filter_map(|p| p.canonicalize().ok()).collect();
    crate::tasks::load_all(cwd)
        .unwrap_or_default()
        .into_iter()
        .find_map(|t| {
            let token = t.doc.split_whitespace().next()?;
            let resolved = super::series::doc_token_candidates(cwd, schema, token)
                .into_iter()
                .filter_map(|c| c.canonicalize().ok())
                .any(|c| hits.contains(&c));
            resolved.then_some(t.id)
        })
}

/// The canonical destination path for an id under a type's directory.
fn dst_for(cwd: &Path, tdef: &TypeDef, nid: &str, slug: &str) -> PathBuf {
    let fname = tdef
        .file_pattern()
        .replace("{id}", nid)
        .replace("{slug}", slug);
    cwd.join(PLANNING_DIR).join(&tdef.dir).join(&fname)
}

/// The identity triple stamped into a document's frontmatter.
struct Identity {
    nid: String,
    title: String,
    state: String,
}

/// Write identity frontmatter and return the canonical destination path.
///
/// Steps: stamp the id/title/state, take the task from the explicit flag or
/// the inferred value, then complete the six-field contract — `anchors` and
/// `verified_at` start empty, and a task that could not be inferred stays
/// empty (the caller warns about it).
fn set_identity(
    cwd: &Path,
    tdef: &TypeDef,
    args: &AdoptArgs<'_>,
    meta: &mut frontmatter::Meta,
    id: &Identity,
    task: Option<&str>,
) -> PathBuf {
    frontmatter::set(meta, "id", &id.nid);
    frontmatter::set(meta, "title", &id.title);
    frontmatter::set(meta, "state", &id.state);
    if let Some(task) = args.task.or(task) {
        frontmatter::set(meta, "task", task);
    }
    if let Some(domain) = args.domain {
        frontmatter::set(meta, "domain", domain);
    }
    frontmatter::complete_contract(meta, |key| match key {
        "id" => id.nid.clone(),
        "task" => task.unwrap_or("").to_string(),
        "state" => id.state.clone(),
        "title" => id.title.clone(),
        _ => String::new(),
    });
    let slug = args
        .slug
        .map(str::to_string)
        .unwrap_or_else(|| slugify(&id.title));
    dst_for(cwd, tdef, &id.nid, &slug)
}

/// Write the destination and drop the source when the move is real.
fn write_and_remove(dst: &Path, src: &Path, meta: &frontmatter::Meta, body: &str) -> Result<()> {
    if let Some(parent) = dst.parent() {
        std::fs::create_dir_all(parent)?;
    }
    frontmatter::write(dst, meta, body)?;
    if src.canonicalize().ok() != dst.canonicalize().ok() {
        std::fs::remove_file(src)?;
    }
    Ok(())
}

fn rel_display(cwd: &Path, path: &Path) -> String {
    path.strip_prefix(cwd)
        .unwrap_or(path)
        .to_string_lossy()
        .to_string()
}

/// Doc references from the live task tree (first token of the `doc` field).
fn referenced_docs(cwd: &Path) -> Vec<String> {
    crate::tasks::load_all(cwd)
        .unwrap_or_default()
        .into_iter()
        .map(|t| t.doc.trim().to_string())
        .filter(|d| !d.is_empty() && d != "—" && d != "-")
        .filter_map(|d| d.split_whitespace().next().map(str::to_string))
        .collect()
}

fn adopt_all(cwd: &Path, schema: &Schema, tdef: &TypeDef, args: &AdoptArgs<'_>) -> Result<()> {
    let src_dir = {
        let p = PathBuf::from(args.path);
        if p.is_absolute() {
            p
        } else {
            cwd.join(p)
        }
    };
    if !src_dir.is_dir() {
        bail!("not a directory: {}", src_dir.display());
    }
    let root = cwd
        .join(PLANNING_DIR)
        .canonicalize()
        .unwrap_or_else(|_| cwd.join(PLANNING_DIR));
    let dir_canon = src_dir.canonicalize().unwrap_or_else(|_| src_dir.clone());
    if !dir_canon.starts_with(&root) {
        bail!(
            "{} is outside {PLANNING_DIR}/; refusing to move it",
            src_dir.display()
        );
    }

    let _guard = crate::state::lock(cwd)?;
    let mut paths = Vec::new();
    walk(&src_dir, true, &mut paths)?;
    paths.sort();

    let indexed: Vec<PathBuf> = collect_files(cwd, tdef)?
        .values()
        .filter_map(|p| p.canonicalize().ok())
        .collect();
    let referenced = referenced_docs(cwd);
    let canonical = canonical_id_re(tdef, args.domain);

    let mut existing: Vec<String> = collect_files(cwd, tdef)?.keys().cloned().collect();
    existing.extend(tdef.static_items.iter().cloned());

    let mut adopted = 0usize;
    let mut kept = 0usize;
    let mut skipped_indexed = 0usize;
    let mut skipped_referenced = 0usize;
    let mut state_reset = 0usize;
    let mut failures: Vec<String> = Vec::new();
    let mut plan = Vec::new();
    let mut touched: Vec<PathBuf> = Vec::new();

    for src in &paths {
        let src_canon = src.canonicalize().unwrap_or_else(|_| src.clone());
        if indexed.contains(&src_canon) {
            skipped_indexed += 1;
            continue;
        }
        // ROADMAP Doc cells use `/`; normalize Windows separators before the
        // reference check or a referenced legacy doc gets moved by mistake.
        // Use the canonical source path: `root` is canonicalized, and a raw
        // `cwd.join(path)` can differ in case/prefix on Windows.
        let rel_w1mer = src_canon
            .strip_prefix(&root)
            .unwrap_or(src)
            .to_string_lossy()
            .replace('\\', "/");
        let is_referenced = referenced.iter().any(|d| {
            let doc = d.replace('\\', "/");
            rel_w1mer.ends_with(&doc) || doc.ends_with(&rel_w1mer)
        });
        if is_referenced && !args.include_referenced {
            skipped_referenced += 1;
            plan.push(format!("skip (referenced) {rel_w1mer}"));
            continue;
        }

        let (mut meta, body) = match frontmatter::read(src) {
            Ok(v) => v,
            Err(e) => {
                failures.push(format!("{rel_w1mer}: {e:#}"));
                plan.push(format!("skip (unreadable) {rel_w1mer}"));
                continue;
            }
        };
        let title = derive_title(&meta, &body, src, args.title);
        // A batch over legacy docs must not abort on one odd state value.
        // An explicit --state is still validated strictly.
        let derived_state = args
            .state
            .map(str::to_string)
            .or_else(|| frontmatter::get(&meta, "state").map(str::to_string))
            .unwrap_or_else(|| tdef.first_state().to_string());
        let state = if args.state.is_some() {
            valid_state(tdef, &derived_state)?;
            derived_state
        } else if tdef.states.is_empty() || tdef.states.iter().any(|s| s == &derived_state) {
            derived_state
        } else {
            state_reset += 1;
            tdef.first_state().to_string()
        };

        // Keep an id that is already canonical and free; otherwise derive one
        // from the filename prefix (a legacy `<id>_<slug>` name carries the id
        // in front of the slug); only then fall back to a fresh sequence id.
        let current_id = frontmatter::get(&meta, "id").map(str::to_string);
        let keep = match (&current_id, &canonical) {
            (Some(id), Some(re)) => {
                re.is_match(id) && !existing.iter().any(|e| e == id) && !id.contains('{')
            }
            _ => false,
        };
        let nid = if keep {
            kept += 1;
            current_id.clone().unwrap()
        } else {
            let stem = src.file_stem().and_then(|s| s.to_str()).unwrap_or("");
            id_from_name(tdef, args.domain, stem)
                .filter(|id| !existing.iter().any(|e| e == id))
                .unwrap_or_else(|| next_id(tdef, None, args.domain, &existing))
        };
        existing.push(nid.clone());

        // Task attribution: the explicit flag first, then any ROADMAP row
        // whose Doc cell resolves to the source or destination path. When
        // neither works the field stays empty and the warning says so.
        let slug = args
            .slug
            .map(str::to_string)
            .unwrap_or_else(|| slugify(&title));
        let planned_dst = dst_for(cwd, tdef, &nid, &slug);
        let inferred_task = args
            .task
            .map(str::to_string)
            .or_else(|| infer_task(cwd, schema, &[src.as_path(), planned_dst.as_path()]));
        if inferred_task.is_none() {
            eprintln!("warning: {rel_w1mer}: no ROADMAP Doc cell resolves to it; left task empty");
        }
        let dst = set_identity(
            cwd,
            tdef,
            args,
            &mut meta,
            &Identity {
                nid: nid.clone(),
                title: title.clone(),
                state: state.clone(),
            },
            inferred_task.as_deref(),
        );
        let rel_dst = rel_display(cwd, &dst);

        if dst.exists() && dst.canonicalize().ok() != src.canonicalize().ok() {
            plan.push(format!(
                "skip (destination exists) {rel_w1mer} -> {rel_dst}  (id={nid})"
            ));
            continue;
        }
        plan.push(format!("adopt {rel_w1mer} -> {rel_dst}  (id={nid})"));
        if args.dry_run {
            adopted += 1;
            continue;
        }
        touched.push(src.clone());
        touched.push(dst.clone());
        let written = write_and_remove(&dst, src, &meta, &body);
        match written {
            Ok(()) => adopted += 1,
            Err(e) => {
                // A partial batch is still progress: keep going, report at the
                // end, and exit non-zero so the caller cannot miss it.
                plan.push(format!("FAILED {rel_w1mer}: {e:#}"));
                failures.push(format!("{rel_w1mer}: {e:#}"));
            }
        }
    }

    for line in &plan {
        println!("{line}");
    }
    if !args.dry_run && !args.no_build && adopted > 0 {
        build_inner(cwd, schema)?;
        touched.push(cwd.join(PLANNING_DIR).join(GRAPH_NAME));
    }
    if !args.dry_run && adopted > 0 {
        wstore::commit_paths(
            cwd,
            &format!("adopt: {} {adopted} doc(s)", args.kind),
            &touched,
        );
    }
    for e in &failures {
        eprintln!("error: {e}");
    }
    println!(
        "{}: {} adopted ({} kept id, {} state reset), {} already indexed, {} referenced (use --include-referenced), {} failed",
        if args.dry_run {
            "would adopt"
        } else {
            "adopted"
        },
        adopted,
        kept,
        state_reset,
        skipped_indexed,
        skipped_referenced,
        failures.len()
    );
    if !failures.is_empty() {
        bail!(
            "{} file(s) could not be adopted; re-run --all after fixing them",
            failures.len()
        );
    }
    Ok(())
}

pub fn run_adopt(cwd: &Path, schema: &Schema, args: &AdoptArgs<'_>) -> Result<()> {
    let tdef = schema.type_def(args.kind)?;
    if args.kind == "task" {
        bail!("adopt does not apply to task rows (use 'new task')");
    }
    if args.all {
        if args.title.is_some() || args.slug.is_some() {
            bail!("--title/--slug apply to a single file; --all derives them per file");
        }
        return adopt_all(cwd, schema, tdef, args);
    }
    let _guard = crate::state::lock(cwd)?;
    let src = {
        let p = PathBuf::from(args.path);
        if p.is_absolute() {
            p
        } else {
            cwd.join(p)
        }
    };
    if !src.is_file() {
        bail!("not a file: {}", src.display());
    }
    let root = cwd
        .join(PLANNING_DIR)
        .canonicalize()
        .unwrap_or_else(|_| cwd.join(PLANNING_DIR));
    let src_canon = src.canonicalize().unwrap_or_else(|_| src.clone());
    if !src_canon.starts_with(&root) {
        bail!(
            "{} is outside {PLANNING_DIR}/; refusing to move it",
            src.display()
        );
    }
    let files = collect_files(cwd, tdef)?;
    let mut existing: Vec<String> = files.keys().cloned().collect();
    existing.extend(tdef.static_items.iter().cloned());
    let (mut meta, body) = frontmatter::read(&src)?;
    let title = derive_title(&meta, &body, &src, args.title);
    let state = args
        .state
        .map(str::to_string)
        .or_else(|| frontmatter::get(&meta, "state").map(str::to_string))
        .unwrap_or_else(|| tdef.first_state().to_string());
    valid_state(tdef, &state)?;
    // Prefer the id the filename already carries (a legacy `<id>_<slug>` name
    // has the id in front of the slug) over a fresh sequence number.
    let stem = src.file_stem().and_then(|s| s.to_str()).unwrap_or("");
    let nid = id_from_name(tdef, args.domain, stem)
        .filter(|id| !existing.iter().any(|e| e == id))
        .unwrap_or_else(|| next_id(tdef, None, args.domain, &existing));
    if nid.contains('{') {
        bail!(
            "id template {:?} did not resolve (resolved: {nid:?})",
            tdef.id
        );
    }
    // Task attribution as in `--all`: explicit flag, then ROADMAP Doc cells
    // resolving to the source or destination path; empty + warning otherwise.
    let rel_src = rel_display(cwd, &src);
    let slug = args
        .slug
        .map(str::to_string)
        .unwrap_or_else(|| slugify(&title));
    let planned_dst = dst_for(cwd, tdef, &nid, &slug);
    let inferred_task = args
        .task
        .map(str::to_string)
        .or_else(|| infer_task(cwd, schema, &[src.as_path(), planned_dst.as_path()]));
    if inferred_task.is_none() {
        eprintln!("warning: {rel_src}: no ROADMAP Doc cell resolves to it; left task empty");
    }

    let dst = set_identity(
        cwd,
        tdef,
        args,
        &mut meta,
        &Identity {
            nid: nid.clone(),
            title: title.clone(),
            state: state.clone(),
        },
        inferred_task.as_deref(),
    );
    let rel_dst = rel_display(cwd, &dst);

    if src_canon == dst.canonicalize().unwrap_or_else(|_| dst.clone()) {
        if args.dry_run {
            println!("would normalize {rel_src} in place  (id={nid})");
            return Ok(());
        }
        write_and_remove(&dst, &src, &meta, &body)?;
        println!("adopted {rel_src} in place  (id={nid})");
    } else {
        if dst.exists() {
            bail!("destination already exists: {rel_dst}");
        }
        if args.dry_run {
            println!("would adopt {rel_src} -> {rel_dst}  (id={nid})");
            return Ok(());
        }
        write_and_remove(&dst, &src, &meta, &body)?;
        println!("adopted {rel_src} -> {rel_dst}  (id={nid})");
    }
    let mut touched = vec![src.clone(), dst.clone()];
    if !args.no_build {
        build_inner(cwd, schema)?;
        touched.push(cwd.join(PLANNING_DIR).join(GRAPH_NAME));
    }
    wstore::commit_paths(cwd, &format!("adopt: {} {nid}", args.kind), &touched);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cmd::roadmap_cmds::{run_set_task, SetTaskArgs};
    use crate::schema::Schema;

    fn scaffold() -> tempfile::TempDir {
        let tmp = tempfile::tempdir().unwrap();
        crate::cmd::init::run(tmp.path()).unwrap();
        tmp
    }

    fn adopt_args<'a>(path: &'a str) -> AdoptArgs<'a> {
        AdoptArgs {
            kind: "detail",
            path,
            title: None,
            slug: None,
            task: None,
            domain: None,
            state: None,
            dry_run: false,
            no_build: true,
            all: false,
            include_referenced: false,
        }
    }

    #[test]
    fn adopt_fills_the_contract_from_filename_and_roadmap() {
        let tmp = scaffold();
        let cwd = tmp.path();
        let legacy_rel = ".w1mer/detail/1336_test262_方向根因分析.md";
        let legacy = cwd.join(legacy_rel);
        std::fs::create_dir_all(legacy.parent().unwrap()).unwrap();
        // A legacy doc: no frontmatter at all, a Chinese slug in the name.
        std::fs::write(&legacy, "# test262 方向根因\n\n正文\n").unwrap();
        // ROADMAP row 12 points its Doc cell at the legacy file.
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

        run_adopt(cwd, &Schema::load(cwd).unwrap(), &adopt_args(legacy_rel)).unwrap();

        // Pure-id destination: the slug left the filename.
        let dst = cwd.join(".w1mer/detail/1336.md");
        assert!(dst.exists(), "expected {}", dst.display());
        assert!(!legacy.exists(), "the legacy file should have been moved");
        let (meta, _) = frontmatter::read(&dst).unwrap();
        // id from the filename prefix, task from the ROADMAP Doc cell.
        assert_eq!(frontmatter::get(&meta, "id"), Some("1336"));
        assert_eq!(frontmatter::get(&meta, "task"), Some("12"));
        assert_eq!(frontmatter::get(&meta, "state"), Some("active"));
        assert_eq!(frontmatter::get(&meta, "title"), Some("test262 方向根因"));
        assert_eq!(frontmatter::get(&meta, "anchors"), Some(""));
        assert_eq!(frontmatter::get(&meta, "verified_at"), Some(""));
    }

    #[test]
    fn adopt_without_a_roadmap_reference_leaves_task_empty() {
        let tmp = scaffold();
        let cwd = tmp.path();
        let legacy_rel = ".w1mer/detail/card.md";
        let legacy = cwd.join(legacy_rel);
        std::fs::create_dir_all(legacy.parent().unwrap()).unwrap();
        std::fs::write(&legacy, "# 无归属卡片\n").unwrap();

        run_adopt(cwd, &Schema::load(cwd).unwrap(), &adopt_args(legacy_rel)).unwrap();

        // No id-like token in `card`: a fresh sequence id, task left empty.
        let dst = cwd.join(".w1mer/detail/01.md");
        assert!(dst.exists(), "expected {}", dst.display());
        let (meta, _) = frontmatter::read(&dst).unwrap();
        assert_eq!(frontmatter::get(&meta, "id"), Some("01"));
        assert_eq!(frontmatter::get(&meta, "task"), Some(""));
        for field in frontmatter::CONTRACT {
            assert!(frontmatter::get(&meta, field).is_some());
        }
    }

    #[test]
    fn id_from_name_covers_the_legacy_shapes() {
        let schema = Schema::load(scaffold().path()).unwrap();
        let detail = schema.type_def("detail").unwrap();
        let review = schema.type_def("review").unwrap();
        let bug = schema.type_def("bug").unwrap();
        // Longest canonical prefix wins for derived ids.
        assert_eq!(
            id_from_name(review, None, "R_08_1_复审结论").as_deref(),
            Some("R_08_1")
        );
        assert_eq!(
            id_from_name(bug, None, "B107_next_steps").as_deref(),
            Some("B107")
        );
        // No canonical match: the leading digit-carrying token is the id.
        assert_eq!(
            id_from_name(detail, None, "1336_test262_方向根因分析").as_deref(),
            Some("1336")
        );
        // A pure-id name without a usable canonical pattern keeps the stem.
        assert_eq!(
            id_from_name(detail, None, "PERF_array_01").as_deref(),
            Some("PERF_array_01")
        );
        // Prose-only stems carry no id.
        assert_eq!(id_from_name(detail, None, "card"), None);
    }
}
