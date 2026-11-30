//! `adopt`: bring hand-written documents into a type's canonical series.

use anyhow::{bail, Result};
use std::path::{Path, PathBuf};

use super::build::build_inner;
use super::series::{collect_files, next_id, valid_state, walk};
use crate::frontmatter;
use crate::schema::{Schema, TypeDef};
use crate::util::{slugify, PLANNING_DIR};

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

/// Doc references from ROADMAP rows (first token of the Doc cell).
fn referenced_docs(cwd: &Path) -> Vec<String> {
    let text =
        std::fs::read_to_string(cwd.join(PLANNING_DIR).join("ROADMAP.md")).unwrap_or_default();
    crate::roadmap::all_rows(&text)
        .into_iter()
        .map(|r| r.doc().trim().to_string())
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
        let heading = body
            .lines()
            .find_map(|l| l.strip_prefix("# ").map(|s| s.trim().to_string()));
        let title = args
            .title
            .map(str::to_string)
            .or_else(|| frontmatter::get(&meta, "title").map(str::to_string))
            .or(heading)
            .unwrap_or_else(|| {
                src.file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("doc")
                    .to_string()
            });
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

        // Keep an id that is already canonical and free; otherwise number it.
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
            next_id(tdef, None, args.domain, &existing)
        };
        existing.push(nid.clone());

        frontmatter::set(&mut meta, "id", &nid);
        frontmatter::set(&mut meta, "title", &title);
        frontmatter::set(&mut meta, "state", &state);
        if let Some(task) = args.task {
            frontmatter::set(&mut meta, "task", task);
        }
        if let Some(domain) = args.domain {
            frontmatter::set(&mut meta, "domain", domain);
        }
        let slug = args
            .slug
            .map(str::to_string)
            .unwrap_or_else(|| slugify(&title));
        let fname = tdef
            .file_pattern()
            .replace("{id}", &nid)
            .replace("{slug}", &slug);
        let dst = cwd.join(PLANNING_DIR).join(&tdef.dir).join(&fname);
        let rel_dst = dst
            .strip_prefix(cwd)
            .unwrap_or(&dst)
            .to_string_lossy()
            .to_string();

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
        let written = (|| -> Result<()> {
            if let Some(parent) = dst.parent() {
                std::fs::create_dir_all(parent)?;
            }
            frontmatter::write(&dst, &meta, &body)?;
            if src.canonicalize().ok() != dst.canonicalize().ok() {
                std::fs::remove_file(src)?;
            }
            Ok(())
        })();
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
    let nid = next_id(tdef, None, args.domain, &existing);
    if nid.contains('{') {
        bail!(
            "id template {:?} did not resolve (resolved: {nid:?})",
            tdef.id
        );
    }
    let (mut meta, body) = frontmatter::read(&src)?;
    let heading = body
        .lines()
        .find_map(|l| l.strip_prefix("# ").map(|s| s.trim().to_string()));
    let title = args
        .title
        .map(str::to_string)
        .or_else(|| frontmatter::get(&meta, "title").map(str::to_string))
        .or(heading)
        .unwrap_or_else(|| {
            src.file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("doc")
                .to_string()
        });
    let state = args
        .state
        .map(str::to_string)
        .or_else(|| frontmatter::get(&meta, "state").map(str::to_string))
        .unwrap_or_else(|| tdef.first_state().to_string());
    valid_state(tdef, &state)?;

    frontmatter::set(&mut meta, "id", &nid);
    frontmatter::set(&mut meta, "title", &title);
    frontmatter::set(&mut meta, "state", &state);
    if let Some(task) = args.task {
        frontmatter::set(&mut meta, "task", task);
    }
    if let Some(domain) = args.domain {
        frontmatter::set(&mut meta, "domain", domain);
    }
    let slug = args
        .slug
        .map(str::to_string)
        .unwrap_or_else(|| slugify(&title));
    let fname = tdef
        .file_pattern()
        .replace("{id}", &nid)
        .replace("{slug}", &slug);
    let dst = cwd.join(PLANNING_DIR).join(&tdef.dir).join(&fname);
    let rel_src = src
        .strip_prefix(cwd)
        .unwrap_or(&src)
        .to_string_lossy()
        .to_string();
    let rel_dst = dst
        .strip_prefix(cwd)
        .unwrap_or(&dst)
        .to_string_lossy()
        .to_string();

    if src_canon == dst.canonicalize().unwrap_or_else(|_| dst.clone()) {
        if args.dry_run {
            println!("would normalize {rel_src} in place  (id={nid})");
            return Ok(());
        }
        frontmatter::write(&dst, &meta, &body)?;
        println!("adopted {rel_src} in place  (id={nid})");
    } else {
        if dst.exists() {
            bail!("destination already exists: {rel_dst}");
        }
        if args.dry_run {
            println!("would adopt {rel_src} -> {rel_dst}  (id={nid})");
            return Ok(());
        }
        if let Some(parent) = dst.parent() {
            std::fs::create_dir_all(parent)?;
        }
        frontmatter::write(&dst, &meta, &body)?;
        std::fs::remove_file(&src)?;
        println!("adopted {rel_src} -> {rel_dst}  (id={nid})");
    }
    if !args.no_build {
        build_inner(cwd, schema)?;
    }
    Ok(())
}
