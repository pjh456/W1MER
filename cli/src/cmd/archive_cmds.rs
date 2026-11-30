//! Archive types: `new`, `adopt`, `set`, `build`, `sync`, and non-task `list`.
//!
//! Content files are the source of truth; `INDEX.md` is a build artifact
//! (single-direction sync). Ids come from the `schema.yaml` type registry.

use anyhow::{anyhow, bail, Result};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::frontmatter;
use crate::schema::{Schema, TypeDef};
use crate::util::{slugify, write_atomic, PLANNING_DIR};

fn walk(dir: &Path, recursive: bool, out: &mut Vec<PathBuf>) -> Result<()> {
    if !dir.is_dir() {
        return Ok(());
    }
    let mut entries: Vec<PathBuf> = std::fs::read_dir(dir)?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .collect();
    entries.sort();
    for p in entries {
        if p.is_dir() {
            if recursive {
                walk(&p, recursive, out)?;
            }
            continue;
        }
        let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if name == "INDEX.md" || name == "CHANGES.md" || name.starts_with('.') {
            continue;
        }
        if p.extension().and_then(|e| e.to_str()) == Some("md") {
            out.push(p);
        }
    }
    Ok(())
}

/// `{id -> path}` for a type. Later files win, matching the Python scan order.
pub fn collect_files(cwd: &Path, tdef: &TypeDef) -> Result<BTreeMap<String, PathBuf>> {
    let dir = cwd.join(PLANNING_DIR).join(&tdef.dir);
    let mut paths = Vec::new();
    walk(&dir, tdef.recursive, &mut paths)?;
    let mut out = BTreeMap::new();
    for p in paths {
        let meta = frontmatter::read_meta(&p)?;
        if let Some(id) = frontmatter::get(&meta, "id") {
            out.insert(id.to_string(), p);
        }
    }
    Ok(out)
}

pub fn find_file(cwd: &Path, tdef: &TypeDef, id: &str) -> Result<PathBuf> {
    collect_files(cwd, tdef)?
        .get(id)
        .cloned()
        .ok_or_else(|| anyhow!("{id} not found"))
}

fn seq_scan(pattern: &str, existing: &[String]) -> Option<String> {
    let start = pattern.find("{seq:")?;
    let rest = &pattern[start + 5..];
    let close = rest.find('}')?;
    let width: usize = rest[..close].parse().ok()?;
    let prefix = &pattern[..start];
    let suffix = &rest[close + 1..];
    let re = regex::Regex::new(&format!(
        r"^{}(\d+){}$",
        regex::escape(prefix),
        regex::escape(suffix)
    ))
    .ok()?;
    let max = existing
        .iter()
        .filter_map(|e| re.captures(e))
        .filter_map(|c| c[1].parse::<u64>().ok())
        .max()
        .unwrap_or(0);
    Some(format!(
        "{prefix}{:0width$}{suffix}",
        max + 1,
        width = width
    ))
}

/// Next id for a type. `{roadmap}` derives from the parent; `{seq:N}`
/// auto-increments; `{domain}` is substituted.
pub fn next_id(
    tdef: &TypeDef,
    parent: Option<&str>,
    domain: Option<&str>,
    existing: &[String],
) -> String {
    let pattern = &tdef.id;
    if let Some(parent) = parent {
        if pattern.contains("{roadmap}") {
            return pattern.replace("{roadmap}", &parent.replace('.', "_"));
        }
    }
    let mut pat = pattern.clone();
    if let Some(d) = domain {
        pat = pat.replace("{domain}", d);
    }
    seq_scan(&pat, existing).unwrap_or(pat)
}

pub fn preorder_sort(ids: Vec<String>, domains: &[String]) -> Vec<String> {
    // Mirrors the Python key `(prefix, numbers, id)`, with perf domains ranked
    // first in their declared semantic order. `R_B048` therefore sorts after
    // every `R_<digits>` id, exactly as before.
    static NUM_RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static PERF_RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let num_re = NUM_RE.get_or_init(|| regex::Regex::new(r"\d+").unwrap());
    let perf_re = PERF_RE.get_or_init(|| regex::Regex::new(r"^PERF_(\w+)_(\d+)$").unwrap());

    let mut keyed: Vec<(u8, usize, String, Vec<u64>, String)> = ids
        .into_iter()
        .map(|id| {
            if !domains.is_empty() {
                if let Some(c) = perf_re.captures(&id) {
                    let dom = &c[1];
                    let seq: u64 = c[2].parse().unwrap_or(0);
                    let idx = domains
                        .iter()
                        .position(|d| d == dom)
                        .unwrap_or(domains.len());
                    return (0, idx, String::new(), vec![seq], id.clone());
                }
            }
            let prefix = id
                .split(|c: char| c.is_ascii_digit())
                .next()
                .unwrap_or("")
                .to_string();
            let nums: Vec<u64> = num_re
                .find_iter(&id)
                .filter_map(|m| m.as_str().parse().ok())
                .collect();
            (1, 0, prefix, nums, id.clone())
        })
        .collect();
    keyed.sort();
    keyed.into_iter().map(|(_, _, _, _, id)| id).collect()
}

fn builtin_template(kind: &str, zh: bool) -> &'static str {
    match (kind, zh) {
        ("review", true) => "# Review {id}\n\n## 结论\n\n（一段话）\n\n## 问题清单\n\n无\n\n## 核查\n\n## 方法与限制\n",
        ("review", false) => "# Review {id}\n\nStatus: {state}\n\n## Conclusion\n\n(one paragraph)\n\n## Findings\n\n- \n",
        ("bug", true) => "# Bug {id}\n\n## 现象\n\n## 根因\n\n## 修复\n\n## 验证\n\n## 回归风险\n",
        ("bug", false) => "# Bug {id}\n\nStatus: {state}\n\n## Symptom\n\n(what fails / error message)\n\n## Root cause\n\n(diagnosis)\n\n## Fix\n\n(approach)\n",
        ("detail", true) => "# Detail {id}\n\n## 结论\n\n## 现状与约束\n\n## 方案\n\n## 改动范围\n\n## 验收\n\n## 风险与遗留\n",
        ("detail", false) => "# Detail {id}\n\nStatus: {state}\n\n(body)\n",
        ("perf", true) => "# PERF {id}\n\n## 瓶颈\n\n## 方案\n\n## 数据\n\n## 结论\n\n## 复现\n",
        ("perf", false) => "# PERF {id}\n\nStatus: {state}\n\n## Bottleneck\n\n## Approach\n\n## Expected value\n",
        ("results", true) => "# {id}\n\n## 本段结论\n\n## 数据\n\n## 与基线对比\n\n## 异常\n",
        (_, true) => "# {id}\n\n",
        (_, false) => "# {id}\n\n",
    }
}

/// Render the body for a new entry: project override first, then built-in.
fn body_for(
    cwd: &Path,
    kind: &str,
    zh: bool,
    id: &str,
    state: &str,
    title: &str,
) -> Result<String> {
    let override_path = cwd
        .join(PLANNING_DIR)
        .join("templates")
        .join(format!("{kind}.md"));
    let src = if override_path.exists() {
        std::fs::read_to_string(&override_path)?
    } else {
        builtin_template(kind, zh).to_string()
    };
    Ok(src
        .replace("{id}", id)
        .replace("{state}", state)
        .replace("{title}", title))
}

fn valid_state(tdef: &TypeDef, state: &str) -> Result<()> {
    if !tdef.states.is_empty() && !tdef.states.iter().any(|s| s == state) {
        bail!("state '{state}' not in [{}]", tdef.states.join(", "));
    }
    Ok(())
}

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
    let rel = path.strip_prefix(cwd).unwrap_or(&path);
    println!("created {}  (id={nid})", rel.display());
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
        .or_else(|| schema.default_str("new", "section"))
        .unwrap_or_else(|| "perf".to_string());
    let title = args
        .title
        .map(str::to_string)
        .unwrap_or_else(|| format!("task {nid}"));
    let doc = args.doc.unwrap_or("—");
    let text = crate::roadmap::insert_row(&text, &nid, &title, doc, &section)?;
    write_atomic(&road, &text)?;
    println!("added task {nid}: {title}  [{section}]");
    Ok(())
}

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
        let rel_w1mer = src
            .strip_prefix(&root)
            .unwrap_or(src)
            .to_string_lossy()
            .to_string();
        let is_referenced = referenced
            .iter()
            .any(|d| rel_w1mer.ends_with(d.as_str()) || d.ends_with(&rel_w1mer));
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

pub fn run_set(
    cwd: &Path,
    schema: &Schema,
    kind: &str,
    id: &str,
    state: Option<&str>,
) -> Result<()> {
    let tdef = schema.type_def(kind)?;
    let state = state.ok_or_else(|| anyhow!("--state required for non-task types"))?;
    valid_state(tdef, state)?;
    let _guard = crate::state::lock(cwd)?;
    let path = find_file(cwd, tdef, id)?;
    let (mut meta, body) = frontmatter::read(&path)?;
    frontmatter::set(&mut meta, "state", state);
    frontmatter::write(&path, &meta, &body)?;
    let rel = path.strip_prefix(cwd).unwrap_or(&path);
    println!("{}: state -> {state}", rel.display());
    Ok(())
}

pub fn run_build(cwd: &Path, schema: &Schema) -> Result<()> {
    // `build` reads every content file and rewrites INDEX.md; a concurrent
    // `new`/`set`/`adopt` must not interleave with that scan.
    let _guard = crate::state::lock(cwd)?;
    build_inner(cwd, schema)
}

/// Build without taking the lock; callers that already hold it use this.
fn build_inner(cwd: &Path, schema: &Schema) -> Result<()> {
    let root = cwd.join(PLANNING_DIR);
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
            rows.push(format!("| {} |", vals.join(" | ")));
        }
        let text = std::fs::read_to_string(&idx)?;
        if !text.contains("<!-- w1mer:rows -->") || !text.contains("<!-- /w1mer:rows -->") {
            continue;
        }
        let text = replace_marked_block(&text, &rows);
        write_atomic(&idx, &text)?;
        let rel = idx.strip_prefix(cwd).unwrap_or(&idx);
        println!("built {}  ({} rows)", rel.display(), rows.len());
    }
    Ok(())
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

pub fn run_sync(cwd: &Path, schema: &Schema, apply: bool) -> Result<()> {
    let _ = schema;
    let root = cwd.join(PLANNING_DIR);
    let changes = root.join("detail").join("CHANGES.md");
    if !changes.exists() {
        bail!(".w1mer/detail/CHANGES.md missing (run 'w1mer init')");
    }
    let _guard = crate::state::lock(cwd)?;
    let (meta, body) = frontmatter::read(&changes)?;
    let deltas = parse_deltas(&body);
    if deltas.is_empty() {
        println!("no deltas in detail/CHANGES.md");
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
    let today = crate::util::today_iso();
    for m in &modules {
        let Some(items) = tagged.get(m) else { continue };
        let path = root.join("codebase").join(format!("{m}.md"));
        if !path.exists() {
            bail!("{} missing", path.display());
        }
        let text = std::fs::read_to_string(&path)?;
        let block: Vec<String> = items.iter().map(|t| format!("- {t}")).collect();
        let text = format!(
            "{}\n\n## Compact {today}\n\n{}\n",
            text.trim_end(),
            block.join("\n")
        );
        write_atomic(&path, &text)?;
        println!("updated {m}.md  (+{} deltas)", items.len());
    }
    let cleared = clear_deltas(&body);
    frontmatter::write(&changes, &meta, &cleared)?;
    println!("cleared detail/CHANGES.md");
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
    let path = cwd.join(PLANNING_DIR).join("detail").join("CHANGES.md");
    if !path.exists() {
        bail!(".w1mer/detail/CHANGES.md missing (run 'w1mer init')");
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

pub fn run_list(
    cwd: &Path,
    schema: &Schema,
    kind: Option<&str>,
    shown: &[&str],
    include_frozen: bool,
) -> Result<()> {
    let types: Vec<(&String, &TypeDef)> = match kind {
        Some(k) => {
            let t = schema.type_def(k)?;
            let name = schema.types.keys().find(|x| x.as_str() == k).unwrap();
            vec![(name, t)]
        }
        None => schema.ordered_types(),
    };
    for (name, tdef) in types {
        if name == "task" {
            crate::cmd::roadmap_cmds::print_tasks(cwd, schema, shown, include_frozen)?;
            continue;
        }
        let files = collect_files(cwd, tdef)?;
        if files.is_empty() {
            continue;
        }
        println!("\n[{name}]");
        for id in preorder_sort(files.keys().cloned().collect(), &tdef.domains) {
            let meta = frontmatter::read_meta(&files[&id])?;
            println!(
                "  {:<8} {:<14} {}",
                id,
                frontmatter::get(&meta, "state").unwrap_or("?"),
                frontmatter::get(&meta, "title").unwrap_or("")
            );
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
    fn sequence_ids() {
        let tdef = TypeDef {
            dir: "detail".into(),
            id: "{seq:02}".into(),
            ..Default::default()
        };
        assert_eq!(next_id(&tdef, Some("231.14"), None, &[]), "01");
        assert_eq!(
            next_id(&tdef, None, None, &["01".into(), "07".into()]),
            "08"
        );
        let review = TypeDef {
            dir: "review".into(),
            id: "R_{roadmap}".into(),
            ..Default::default()
        };
        assert_eq!(next_id(&review, Some("05.1"), None, &[]), "R_05_1");
    }
}
