//! `w1mer relocate`: retire the series directories into the task tree.
//!
//! The mapping: `review` docs become `tasks/<task>/review.md`, `detail` and
//! `bug` docs become `tasks/<task>/plan.md` (numbered slots for further
//! copies), the series the schema's `series:` key marks `residual` and every
//! doc without a task edge land in the `.w1mer/docs/` residual directory.
//! Attribution follows three sources in order: the task `doc` fields
//! (reverse lookup), the doc's frontmatter `task`, and `body_ref` mentions
//! by docs that carry a task.
//!
//! Disposition is one code path: `--plan` and `--apply` both build the same
//! [`Move`] rows from the same `series:` config and the same attribution,
//! so a doc cannot land differently between the two modes (a test pins the
//! invariant). Projects without a `series:` declaration keep the pure
//! attribution heuristic.
//!
//! `--plan` prints the mapping table without touching anything — it is the
//! construction drawing for parallel movers. `--apply` moves the files,
//! rewrites the task `doc` fields and every doc-to-doc reference, and removes
//! the emptied series directories. Apply commits the paths it moved and
//! rewrote to the nested repo but does not build the graph (the orchestrator
//! still runs `build` once all pieces are in). Re-running is safe: a doc whose
//! source is gone is skipped.

use anyhow::{bail, Context, Result};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use super::build::body_md_tokens;
use super::series::doc_token_candidates;
use crate::cmd::sidecar;
use crate::frontmatter;
use crate::schema::{Schema, SeriesDisposition, TypeDef};
use crate::tasks;
use crate::util::PLANNING_DIR;
use crate::wstore;

/// The residual directory for domain logs and ownerless docs.
pub const RESIDUAL_DIR: &str = "docs";

/// Whether the schema's `series:` config sends this series to the residual
/// directory. Keys accepted: the type name and its directory, so a project
/// may declare either spelling (`perf:` or `performance:`). Without a
/// declaration the attribution heuristic decides.
fn residual_by_config(schema: &Schema, keys: &[&str]) -> bool {
    matches!(
        schema.series_disposition(keys),
        Some(SeriesDisposition::Residual)
    )
}

pub struct RelocateArgs<'a> {
    /// Print the mapping table; change nothing.
    pub plan: bool,
    /// Move the files, rewrite references, remove emptied series dirs.
    pub apply: bool,
    /// Restrict to one series type.
    pub series: Option<&'a str>,
    /// Explicit source paths (repeatable); `.w1mer/`-relative or repo-relative.
    pub docs: Vec<&'a str>,
    /// Machine-readable output.
    pub json: bool,
    /// Skip the per-doc attribution uniqueness assertion: ambiguous docs
    /// move to their lowest task id instead of being skipped.
    pub no_verify: bool,
}

/// One document's relocation decision.
#[derive(Debug, Clone)]
pub struct Move {
    /// `.w1mer/`-relative source path.
    pub source: String,
    /// Series type name (`detail`, `review`, ...).
    pub series: String,
    /// Owning task id; `None` for residual docs.
    pub task: Option<String>,
    /// `.w1mer/`-relative target path.
    pub target: String,
    /// `ok`, `residual` (schema `series:` residual or no task edge),
    /// `ambiguous` (multiple candidate tasks; skipped at apply unless
    /// `--no-verify`), `already` (source gone or the doc already sits at
    /// its residual landing), `changes` (the CHANGES.md log).
    pub note: &'static str,
}

/// One hot document in the attribution corpus: a series doc, a task sidecar
/// or a residual doc — anything that can mention another doc in its body.
struct HotDoc {
    rel: String,
    path: PathBuf,
    /// Frontmatter `task`, else the task whose `doc` field points here.
    task: Option<String>,
}

/// The shared context of one relocate run.
struct Ctx<'a> {
    /// Canonical doc path -> task ids whose `doc` field resolves to it.
    doc_tasks: BTreeMap<PathBuf, Vec<String>>,
    /// The hot-doc corpus.
    hot: Vec<HotDoc>,
    by_file: BTreeMap<String, PathBuf>,
    _schema: &'a Schema,
}

impl<'a> Ctx<'a> {
    fn build(cwd: &Path, schema: &'a Schema) -> Result<Ctx<'a>> {
        let root = cwd.join(PLANNING_DIR);
        let ts = tasks::load_all(cwd)?;
        let mut doc_tasks: BTreeMap<PathBuf, Vec<String>> = BTreeMap::new();
        for t in &ts {
            let token = t.doc.split_whitespace().next().unwrap_or("");
            if token.is_empty() || token == "—" || token == "-" {
                continue;
            }
            for cand in doc_token_candidates(cwd, schema, token) {
                if let Ok(canon) = cand.canonicalize() {
                    doc_tasks.entry(canon).or_default().push(t.id.clone());
                }
            }
        }
        // The hot corpus: every series dir (INDEX.md included), every task
        // sidecar, and whatever already sits in the residual directory.
        let mut hot: Vec<HotDoc> = Vec::new();
        let mut by_file: BTreeMap<String, PathBuf> = BTreeMap::new();
        let mut add = |path: PathBuf, root: &Path, hot: &mut Vec<HotDoc>| -> Result<()> {
            let rel = path
                .strip_prefix(root)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            let (meta, body) = frontmatter::read(&path)?;
            let fm = frontmatter::get(&meta, "task")
                .filter(|t| !t.trim().is_empty())
                .map(str::to_string);
            let task = fm.or_else(|| {
                let canon = path.canonicalize().ok()?;
                doc_tasks.get(&canon)?.first().cloned()
            });
            hot.push(HotDoc {
                rel: rel.clone(),
                task,
                path: path.clone(),
            });
            if let Some(file) = path.file_name().and_then(|n| n.to_str()) {
                by_file.entry(file.to_string()).or_insert(path);
            }
            let _ = body;
            Ok(())
        };
        for (name, tdef) in schema.ordered_types() {
            if name == "task" {
                continue;
            }
            let dir = root.join(&tdef.dir);
            let mut paths = Vec::new();
            walk_all_md(&dir, &mut paths);
            paths.sort();
            for p in paths {
                add(p, &root, &mut hot)?;
            }
        }
        for sc in sidecar::walk_all(cwd) {
            add(sc.path, &root, &mut hot)?;
        }
        let residual = root.join(RESIDUAL_DIR);
        let mut paths = Vec::new();
        walk_all_md(&residual, &mut paths);
        paths.sort();
        for p in paths {
            add(p, &root, &mut hot)?;
        }
        Ok(Ctx {
            doc_tasks,
            hot,
            by_file,
            _schema: schema,
        })
    }

    /// The attribution of one doc: candidates from the `doc` fields first,
    /// then the frontmatter `task`, then the tasks of docs mentioning it.
    /// Returns `(task, ambiguous)`.
    fn attribute(
        &self,
        rel: &str,
        path: &Path,
        meta: &frontmatter::Meta,
    ) -> (Option<String>, bool) {
        let mut candidates: BTreeSet<String> = BTreeSet::new();
        let canon = path.canonicalize().ok();
        if let Some(c) = &canon {
            if let Some(ids) = self.doc_tasks.get(c) {
                candidates.extend(ids.iter().cloned());
            }
        }
        if candidates.is_empty() {
            if let Some(fm) = frontmatter::get(meta, "task") {
                if !fm.trim().is_empty() {
                    candidates.insert(fm.trim().to_string());
                }
            }
        }
        if candidates.is_empty() {
            // body_ref fallback: the tasks of the docs that mention this one.
            for h in &self.hot {
                if h.rel == rel {
                    continue;
                }
                let Ok((_, body)) = frontmatter::read(&h.path) else {
                    continue;
                };
                if body_mentions(&body, rel, &self.by_file) {
                    if let Some(t) = &h.task {
                        candidates.insert(t.clone());
                    }
                }
            }
        }
        let ambiguous = candidates.len() > 1;
        (candidates.into_iter().next(), ambiguous)
    }
}

/// Whether a doc body mentions `rel` (as a full path or a bare file name).
fn body_mentions(body: &str, rel: &str, by_file: &BTreeMap<String, PathBuf>) -> bool {
    let want = rel.to_string();
    let want_file = rel.rsplit('/').next().unwrap_or(rel).to_string();
    body_md_tokens(body).iter().any(|tok| {
        let t = tok
            .strip_prefix("./")
            .map(str::to_string)
            .or_else(|| tok.strip_prefix(".w1mer/").map(str::to_string))
            .unwrap_or_else(|| tok.to_string());
        if t == want {
            return true;
        }
        by_file
            .get(&want_file)
            .map(|p| p.to_string_lossy().replace('\\', "/").ends_with(&t))
            .unwrap_or(false)
    })
}

/// Every `.md` under `dir`, recursion included, INDEX.md and CHANGES.md too.
fn walk_all_md(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut subdirs = Vec::new();
    for e in entries.flatten() {
        let p = e.path();
        if p.is_dir() {
            subdirs.push(p);
        } else if p.extension().and_then(|e| e.to_str()) == Some("md") {
            out.push(p);
        }
    }
    subdirs.sort();
    for d in subdirs {
        walk_all_md(&d, out);
    }
}

/// The role a series maps to: `review` keeps review, everything else
/// becomes the task's plan. The basis is the type name when known, so the
/// `--doc` path (which labels by directory) and the full-scope path (which
/// labels by type name) agree.
fn role_for_type(series: &str) -> &'static str {
    if series == "review" {
        "review"
    } else {
        "plan"
    }
}

/// The role basis of a series label: the declared type name when the label
/// is a directory, the label itself otherwise.
fn role_basis(schema: &Schema, series: &str) -> String {
    schema
        .ordered_types()
        .into_iter()
        .find(|(name, tdef)| *name != "task" && tdef.dir == series)
        .map(|(name, _)| name.clone())
        .unwrap_or_else(|| series.to_string())
}

/// Resolve a `--doc` argument to a path under the planning root. The series
/// label is the first path segment when it is a declared type's directory
/// (else `other`); the declared type name comes along when there is one,
/// so disposition and role lookups see the same keys in every mode. A doc
/// already in the residual directory carries its series in the second
/// segment (`docs/<series>/<file>`): the landing zone is not a series.
fn resolve_doc(
    cwd: &Path,
    root: &Path,
    schema: &Schema,
    raw: &str,
) -> Result<(PathBuf, String, Option<String>)> {
    let trimmed = raw.strip_prefix(&format!("{PLANNING_DIR}/")).unwrap_or(raw);
    let mut candidates = vec![cwd.join(trimmed), root.join(trimmed)];
    if !raw.starts_with(&format!("{PLANNING_DIR}/")) {
        candidates.push(root.join(raw));
    }
    let path = candidates
        .into_iter()
        .find(|p| p.is_file())
        .with_context(|| format!("doc not found: {raw}"))?;
    let rel = path
        .strip_prefix(root)
        .unwrap_or(&path)
        .to_string_lossy()
        .replace('\\', "/");
    let mut segments = rel.split('/').filter(|s| !s.is_empty());
    let first = segments.next().unwrap_or("");
    let dir = if first == RESIDUAL_DIR {
        segments.next().unwrap_or("other")
    } else {
        first
    };
    // The segment is the series dir only when it is a declared type.
    let tname = schema
        .ordered_types()
        .iter()
        .find(|(name, tdef)| *name != "task" && tdef.dir == dir)
        .map(|(name, _)| name.to_string());
    let series = if tname.is_some() || first != RESIDUAL_DIR {
        dir.to_string()
    } else {
        "other".to_string()
    };
    Ok((path, series, tname))
}

/// The series types in scope: `--series` wins, `--doc` paths contribute their
/// inferred types, otherwise every non-task type.
fn scope_types(schema: &Schema, args: &RelocateArgs<'_>) -> Vec<(String, TypeDef)> {
    if let Some(s) = args.series {
        return vec![(s.to_string(), schema.type_def(s).unwrap().clone())];
    }
    schema
        .ordered_types()
        .into_iter()
        .filter(|(name, _)| *name != "task")
        .map(|(name, tdef)| (name.clone(), tdef.clone()))
        .collect()
}

/// The inventory for `--plan`: every doc of the scope plus the CHANGES.md
/// logs, each with its attribution and target. `--apply` consumes the same
/// rows, so the two modes can never disagree about a doc's destination.
pub fn plan_moves(cwd: &Path, schema: &Schema, args: &RelocateArgs<'_>) -> Result<Vec<Move>> {
    let root = cwd.join(PLANNING_DIR);
    let ctx = Ctx::build(cwd, schema)?;
    let mut moves: Vec<Move> = Vec::new();
    // Slot counters per (task, role): existing files first, then the
    // batch's own assignments keep the numbers apart.
    let mut slots: BTreeMap<(String, String), usize> = BTreeMap::new();

    let mut seen: BTreeSet<PathBuf> = BTreeSet::new();
    if !args.docs.is_empty() {
        for raw in &args.docs {
            let (path, series, tname) = resolve_doc(cwd, &root, schema, raw)?;
            if !seen.insert(path.clone()) {
                continue;
            }
            // The root mapping also applies to explicit --doc paths: a
            // delta log referenced by several tasks is not "ambiguous",
            // it simply moves to the archive root.
            if path.file_name().and_then(|n| n.to_str()) == Some("CHANGES.md") {
                moves.push(changes_move(&root, &path, series));
                continue;
            }
            let keys: Vec<&str> = match &tname {
                Some(t) => vec![t.as_str(), series.as_str()],
                None => vec![series.as_str()],
            };
            let residual = residual_by_config(schema, &keys);
            let role = role_for_type(tname.as_deref().unwrap_or(&series));
            moves.push(plan_one(
                &root, &ctx, path, series, residual, role, &mut slots,
            )?);
        }
    } else {
        for (series, tdef) in scope_types(schema, args) {
            let dir = root.join(&tdef.dir);
            let mut paths = Vec::new();
            walk_all_md(&dir, &mut paths);
            paths.sort();
            for path in paths {
                if !seen.insert(path.clone()) {
                    continue;
                }
                let name = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("")
                    .to_string();
                if name == "CHANGES.md" {
                    moves.push(changes_move(&root, &path, series.clone()));
                    continue;
                }
                let residual = residual_by_config(schema, &[&series, &tdef.dir]);
                moves.push(plan_one(
                    &root,
                    &ctx,
                    path,
                    series.clone(),
                    residual,
                    role_for_type(&series),
                    &mut slots,
                )?);
            }
        }
    }
    Ok(moves)
}

/// The CHANGES.md special case: a series delta log moves to the archive
/// root whatever mode discovered it (full scope or an explicit `--doc`),
/// so the root mapping never depends on the scope branch.
fn changes_move(root: &Path, path: &Path, series: String) -> Move {
    Move {
        source: rel_of(root, path),
        series,
        task: None,
        target: "CHANGES.md".to_string(),
        note: "changes",
    }
}

/// One doc's plan row: attribution, target slot, residual landing.
fn plan_one(
    root: &Path,
    ctx: &Ctx<'_>,
    path: PathBuf,
    series: String,
    residual: bool,
    role: &'static str,
    slots: &mut BTreeMap<(String, String), usize>,
) -> Result<Move> {
    let source = rel_of(root, &path);
    let (meta, _) = frontmatter::read(&path)?;
    let (task, ambiguous) = ctx.attribute(&source, &path, &meta);
    if residual || task.is_none() {
        let target = residual_target(root, &source);
        // The doc already sits at its residual landing: nothing to move.
        let note = if target == source {
            "already"
        } else if ambiguous {
            "ambiguous"
        } else {
            "residual"
        };
        return Ok(Move {
            source,
            series,
            task,
            target,
            note,
        });
    }
    let tid = task.clone().unwrap();
    let key = (tid.clone(), role.to_string());
    let used = *slots.get(&key).unwrap_or(&0);
    slots.insert(key, used + 1);
    let tdir = tasks::tree_under(&root.join(tasks::TASKS_DIR), &tid);
    // Existing files keep their numbers; the batch continues after them.
    let mut n = 1usize;
    loop {
        let name = if n == 1 {
            format!("{role}.md")
        } else {
            format!("{role}-{n}.md")
        };
        if !tdir.join(&name).exists() && n > used {
            return Ok(Move {
                source,
                series,
                task: Some(tid.clone()),
                target: format!("tasks/{}/{}", tid.replace('.', "/"), name),
                note: if ambiguous { "ambiguous" } else { "ok" },
            });
        }
        n += 1;
    }
}

fn rel_of(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

/// The residual landing of a doc: `docs/<series>/<file>`, numbered on a
/// collision. A doc already under `docs/` keeps its series segment, so the
/// landing of a landed doc is its own path.
fn residual_target(root: &Path, source: &str) -> String {
    let path = root.join(source);
    let mut segments = source.split('/').filter(|s| !s.is_empty());
    let first = segments.next().unwrap_or("");
    let series = if first == RESIDUAL_DIR {
        segments.next().unwrap_or("misc")
    } else {
        first
    };
    let file = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("doc.md");
    let (stem, ext) = match file.rsplit_once('.') {
        Some((s, e)) => (s.to_string(), format!(".{e}")),
        None => (file.to_string(), String::new()),
    };
    let mut n = 1usize;
    loop {
        let name = if n == 1 {
            file.to_string()
        } else {
            format!("{stem}-{n}{ext}")
        };
        let target = format!("{RESIDUAL_DIR}/{series}/{name}");
        if !root.join(&target).exists() || target == source {
            return target;
        }
        n += 1;
    }
}

pub fn run(cwd: &Path, schema: &Schema, args: &RelocateArgs<'_>) -> Result<()> {
    if !args.plan && !args.apply {
        bail!("relocate needs --plan or --apply");
    }
    if args.apply {
        return apply(cwd, schema, args);
    }
    let moves = plan_moves(cwd, schema, args)?;
    if args.json {
        let payload = serde_json::json!({
            "moves": moves.iter().map(|m| serde_json::json!({
                "source": m.source,
                "series": m.series,
                "task": m.task,
                "target": m.target,
                "note": m.note,
            })).collect::<Vec<_>>(),
        });
        println!("{}", serde_json::to_string_pretty(&payload)?);
        return Ok(());
    }
    let header = format!(
        "{:<10} {:<44} {:<8} {}",
        "series", "source", "task", "target"
    );
    println!("{header}");
    for m in &moves {
        println!(
            "{:<10} {:<44} {:<8} {}  [{}]",
            m.series,
            m.source,
            m.task.as_deref().unwrap_or("—"),
            m.target,
            m.note
        );
    }
    let mut by_series: BTreeMap<&str, (usize, usize, usize)> = BTreeMap::new();
    for m in &moves {
        let e = by_series.entry(&m.series).or_default();
        e.0 += 1;
        if m.note == "ambiguous" {
            e.1 += 1;
        } else if m.note == "residual" {
            e.2 += 1;
        }
    }
    for (series, (total, amb, res)) in by_series {
        println!("relocate plan: {series}: {total} doc(s), {amb} ambiguous, {res} residual");
    }
    Ok(())
}

/// The apply pass: move, rewrite, prune. No build, no commit — the
/// orchestrator closes the wave.
fn apply(cwd: &Path, schema: &Schema, args: &RelocateArgs<'_>) -> Result<()> {
    let _guard = crate::state::lock(cwd)?;
    let root = cwd.join(PLANNING_DIR);
    let moves = plan_moves(cwd, schema, args)?;
    let mut moved = 0usize;
    let mut already = 0usize;
    let mut ambiguous_skipped: Vec<String> = Vec::new();
    let mut errors: Vec<String> = Vec::new();
    let mut pairs: Vec<(String, String)> = Vec::new();

    for m in &moves {
        let src = root.join(&m.source);
        if !src.is_file() {
            already += 1;
            continue;
        }
        // The doc already sits at its residual landing: nothing to do.
        if m.note == "already" {
            already += 1;
            continue;
        }
        if m.note == "ambiguous" && !args.no_verify {
            ambiguous_skipped.push(m.source.clone());
            continue;
        }
        // Re-derive the target at apply time: earlier pieces of the wave may
        // have taken slots since the plan was printed.
        let target =
            if m.target.starts_with(RESIDUAL_DIR) || m.task.is_none() || m.note == "changes" {
                if m.note == "changes" {
                    "CHANGES.md".to_string()
                } else {
                    residual_target(&root, &m.source)
                }
            } else {
                // The role basis resolves the label the same way the plan
                // did: a directory label maps to its declared type name.
                let role = role_for_type(&role_basis(schema, &m.series));
                let tdir = tasks::tree_under(&tasks::dir(cwd), &m.task.clone().unwrap());
                std::fs::create_dir_all(&tdir)?;
                rel_of(&root, &sidecar::next_slot(&tdir, role))
            };
        let dst = root.join(&target);
        if m.note == "changes" && dst.exists() {
            // A root CHANGES.md already exists: the legacy log stays put.
            already += 1;
            continue;
        }
        if dst.exists() && dst != src {
            errors.push(format!("{}: destination exists: {}", m.source, target));
            continue;
        }
        if let Some(parent) = dst.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::rename(&src, &dst)
            .with_context(|| format!("cannot move {} -> {}", m.source, target))?;
        pairs.push((m.source.clone(), target.clone()));
        moved += 1;
        println!("moved {} -> {}  [{}]", m.source, target, m.note);
    }

    // Reference rewrite: task doc fields (live and archived) and every doc
    // body, exact path strings, longest source first.
    pairs.sort_by_key(|(old, _)| std::cmp::Reverse(old.len()));
    let mut rewritten = 0usize;
    let mut rewritten_paths: Vec<PathBuf> = Vec::new();
    for file in rewrite_targets(&root)? {
        let Ok(text) = std::fs::read_to_string(&file) else {
            continue;
        };
        let mut out = text.clone();
        for (old, new) in &pairs {
            out = out.replace(old, new);
            out = out.replace(
                &format!("{PLANNING_DIR}/{old}"),
                &format!("{PLANNING_DIR}/{new}"),
            );
        }
        if out != text {
            std::fs::write(&file, &out)?;
            rewritten_paths.push(file);
            rewritten += 1;
        }
    }

    // Prune the emptied series directories.
    let mut pruned = 0usize;
    for (_series, tdef) in scope_types(schema, args) {
        let dir = root.join(&tdef.dir);
        if dir.is_dir() && std::fs::read_dir(&dir)?.next().is_none() {
            std::fs::remove_dir(&dir)?;
            pruned += 1;
        }
    }

    println!(
        "relocate apply: {moved} moved, {already} already moved, {} ambiguous skipped, \
         {rewritten} file(s) rewritten, {pruned} series dir(s) pruned",
        ambiguous_skipped.len()
    );
    for s in &ambiguous_skipped {
        println!("ambiguous (skipped): {s}");
    }
    for e in &errors {
        eprintln!("error: {e}");
    }
    let mut touched: Vec<PathBuf> = Vec::new();
    for (src, dst) in &pairs {
        touched.push(root.join(src));
        touched.push(root.join(dst));
    }
    touched.extend(rewritten_paths);
    wstore::commit_paths(
        cwd,
        &format!("relocate: {moved} moved, {rewritten} rewritten"),
        &touched,
    );
    if !errors.is_empty() {
        bail!("{} doc(s) could not be moved", errors.len());
    }
    Ok(())
}

/// Every file whose old-path references must be rewritten: the task files of
/// both trees and every `.md` under `.w1mer/` except the cold archive and
/// the snapshots.
fn rewrite_targets(root: &Path) -> Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    for tree in [root.join(tasks::TASKS_DIR), root.join(tasks::ARCHIVE_DIR)] {
        let mut stack = vec![tree];
        while let Some(dir) = stack.pop() {
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for e in entries.flatten() {
                let p = e.path();
                if p.is_dir() {
                    stack.push(p);
                } else if p.file_name().and_then(|n| n.to_str()) == Some(tasks::TASK_FILE) {
                    out.push(p);
                }
            }
        }
    }
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for e in entries.flatten() {
            let p = e.path();
            let name = e.file_name().to_string_lossy().to_string();
            if p.is_dir() {
                if name == ".git" || name == "archive" || name == "snapshots" {
                    continue;
                }
                stack.push(p);
            } else if p.extension().and_then(|x| x.to_str()) == Some("md") {
                out.push(p);
            }
        }
    }
    out.sort();
    out.dedup();
    Ok(out)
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

    fn write_doc(cwd: &Path, rel: &str, task: &str, body: &str) {
        let path = cwd.join(PLANNING_DIR).join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let stem = path.file_stem().unwrap().to_string_lossy().to_string();
        let meta = vec![
            ("id".to_string(), stem.clone()),
            ("task".to_string(), task.to_string()),
            ("state".to_string(), "active".to_string()),
            ("title".to_string(), format!("T {stem}")),
            ("anchors".to_string(), String::new()),
            ("verified_at".to_string(), String::new()),
        ];
        frontmatter::write(&path, &meta, body).unwrap();
    }

    fn register(cwd: &Path, id: &str, doc: Option<&str>) {
        run_set_task(
            cwd,
            &Schema::load(cwd).unwrap(),
            &SetTaskArgs {
                id,
                state: None,
                effect: None,
                section: None,
                register_if_missing: true,
                title: Some(id),
                doc,
                auto_close: false,
                goal: None,
                acceptance: Vec::new(),
            },
        )
        .unwrap();
    }

    fn args(plan: bool, apply: bool) -> RelocateArgs<'static> {
        RelocateArgs {
            plan,
            apply,
            series: None,
            docs: Vec::new(),
            json: false,
            no_verify: false,
        }
    }

    fn args_doc<'a>(plan: bool, doc: &'a str) -> RelocateArgs<'a> {
        RelocateArgs {
            plan,
            apply: false,
            series: None,
            docs: vec![doc],
            json: false,
            no_verify: false,
        }
    }

    /// Replace the scaffold's default `series:` block with `block`.
    fn add_series_cfg(cwd: &Path, block: &str) {
        let path = cwd.join(PLANNING_DIR).join("schema.yaml");
        let mut text = std::fs::read_to_string(&path).unwrap();
        if let Some(cut) = text.find("\n# Series dispositions") {
            text.truncate(cut);
        }
        text.push_str(block);
        std::fs::write(&path, text).unwrap();
    }

    /// Drop the `series:` block entirely: the undeclared-series behavior.
    fn strip_series_cfg(cwd: &Path) {
        let path = cwd.join(PLANNING_DIR).join("schema.yaml");
        let text = std::fs::read_to_string(&path).unwrap();
        let cut = text
            .find("\n# Series dispositions")
            .expect("the template schema ships the series block");
        std::fs::write(&path, &text[..cut]).unwrap();
    }

    /// The fixture the spec asks for: three series, every attribution path.
    fn fixture() -> tempfile::TempDir {
        let tmp = scaffold();
        let cwd = tmp.path();
        register(cwd, "12", None);
        register(cwd, "13", Some("detail/02.md"));
        // detail/01.md: frontmatter task 12; mentions detail/04.md.
        write_doc(cwd, "detail/01.md", "12", "参见 detail/04.md。\n");
        // detail/02.md: no frontmatter task; task 13's doc field points here.
        write_doc(cwd, "detail/02.md", "", "");
        // detail/03.md: nobody knows it.
        write_doc(cwd, "detail/03.md", "", "");
        // detail/04.md: body_ref fallback — only task 12's doc mentions it.
        write_doc(cwd, "detail/04.md", "", "");
        // review/R_12.md: frontmatter task 12.
        write_doc(cwd, "review/R_12.md", "12", "");
        // performance: domain log — residual via the template's series
        // config, even with a task edge.
        write_doc(cwd, "performance/PERF_01.md", "12", "");
        // The legacy delta log rides along; the fresh scaffold's root
        // CHANGES.md steps aside so the move has somewhere to land.
        std::fs::remove_file(cwd.join(PLANNING_DIR).join("CHANGES.md")).ok();
        std::fs::write(
            cwd.join(PLANNING_DIR).join("detail").join("CHANGES.md"),
            "# C\n",
        )
        .unwrap();
        tmp
    }

    #[test]
    fn plan_table_gives_every_doc_a_target() {
        let tmp = fixture();
        let cwd = tmp.path();
        let moves = plan_moves(cwd, &Schema::load(cwd).unwrap(), &args(true, false)).unwrap();
        let of = |src: &str| moves.iter().find(|m| m.source == src).unwrap();
        // frontmatter task -> plan slot.
        assert_eq!(of("detail/01.md").target, "tasks/12/plan.md");
        assert_eq!(of("detail/01.md").task.as_deref(), Some("12"));
        // doc-field reverse lookup wins.
        assert_eq!(of("detail/02.md").target, "tasks/13/plan.md");
        assert_eq!(of("detail/02.md").task.as_deref(), Some("13"));
        // body_ref fallback: task 12's doc mentions it.
        assert_eq!(of("detail/04.md").task.as_deref(), Some("12"));
        assert_eq!(of("detail/04.md").target, "tasks/12/plan-2.md");
        // no edge at all -> residual.
        assert_eq!(of("detail/03.md").target, "docs/detail/03.md");
        assert_eq!(of("detail/03.md").note, "residual");
        // review keeps the review slot.
        assert_eq!(of("review/R_12.md").target, "tasks/12/review.md");
        // domain log -> residual via the schema `series:` config, even with a task.
        assert_eq!(
            of("performance/PERF_01.md").target,
            "docs/performance/PERF_01.md"
        );
        assert_eq!(of("performance/PERF_01.md").note, "residual");
        // the delta log moves to the root.
        assert_eq!(of("detail/CHANGES.md").target, "CHANGES.md");
        assert_eq!(of("detail/CHANGES.md").note, "changes");
        // The plan touched nothing.
        assert!(cwd.join(PLANNING_DIR).join("detail/01.md").is_file());
    }

    #[test]
    fn apply_moves_rewrites_references_and_prunes() {
        let tmp = fixture();
        let cwd = tmp.path();
        run(cwd, &Schema::load(cwd).unwrap(), &args(false, true)).unwrap();
        // The files landed.
        let w = |rel: &str| cwd.join(PLANNING_DIR).join(rel);
        assert!(w("tasks/12/plan.md").is_file());
        assert!(w("tasks/12/plan-2.md").is_file());
        assert!(w("tasks/13/plan.md").is_file());
        assert!(w("tasks/12/review.md").is_file());
        assert!(w("docs/detail/03.md").is_file());
        assert!(w("docs/performance/PERF_01.md").is_file());
        assert!(w("CHANGES.md").is_file());
        // The task doc field was rewritten to the new path.
        let t13 = tasks::load_one(cwd, "13").unwrap().unwrap();
        assert_eq!(t13.doc, "tasks/13/plan.md");
        // The body reference was rewritten too.
        let (_, body) = frontmatter::read(&w("tasks/12/plan.md")).unwrap();
        assert!(body.contains("tasks/12/plan-2.md"), "{body}");
        assert!(!body.contains("detail/04.md"), "{body}");
        // The emptied series directories are gone.
        assert!(!w("detail").exists());
        assert!(!w("review").exists());
        assert!(!w("performance").exists());
        // apply commits its moved paths but does not build the graph.
        let log = std::process::Command::new("git")
            .args(["log", "--format=%s", "-1"])
            .current_dir(cwd.join(PLANNING_DIR))
            .output()
            .unwrap();
        let log = String::from_utf8_lossy(&log.stdout);
        assert!(log.contains("relocate: "), "{log}");
    }

    #[test]
    fn ambiguous_docs_skip_by_default_and_move_with_no_verify() {
        let tmp = scaffold();
        let cwd = tmp.path();
        register(cwd, "12", Some("detail/01.md"));
        register(cwd, "13", Some("detail/01.md"));
        write_doc(cwd, "detail/01.md", "", "");
        // Two doc fields resolve to one doc: ambiguous.
        let moves = plan_moves(cwd, &Schema::load(cwd).unwrap(), &args(true, false)).unwrap();
        let m = moves.iter().find(|m| m.source == "detail/01.md").unwrap();
        assert_eq!(m.note, "ambiguous");
        assert_eq!(m.task.as_deref(), Some("12")); // the lowest id is the fallback
                                                   // Default apply skips it.
        run(cwd, &Schema::load(cwd).unwrap(), &args(false, true)).unwrap();
        assert!(cwd.join(PLANNING_DIR).join("detail/01.md").is_file());
        // --no-verify moves it to the lowest id.
        let mut a = args(false, true);
        a.no_verify = true;
        run(cwd, &Schema::load(cwd).unwrap(), &a).unwrap();
        assert!(cwd.join(PLANNING_DIR).join("tasks/12/plan.md").is_file());
        assert!(!cwd.join(PLANNING_DIR).join("detail/01.md").exists());
    }

    #[test]
    fn a_second_apply_skips_moved_docs() {
        let tmp = fixture();
        let cwd = tmp.path();
        run(cwd, &Schema::load(cwd).unwrap(), &args(false, true)).unwrap();
        // The second pass sees no sources left: idempotent, no errors.
        run(cwd, &Schema::load(cwd).unwrap(), &args(false, true)).unwrap();
        assert!(cwd.join(PLANNING_DIR).join("tasks/12/plan.md").is_file());
    }

    #[test]
    fn explicit_docs_narrow_the_scope() {
        let tmp = fixture();
        let cwd = tmp.path();
        let a = RelocateArgs {
            plan: false,
            apply: true,
            series: None,
            docs: vec!["detail/01.md"],
            json: false,
            no_verify: false,
        };
        run(cwd, &Schema::load(cwd).unwrap(), &a).unwrap();
        // Only the named doc moved; the rest of the fixture stayed.
        assert!(cwd.join(PLANNING_DIR).join("tasks/12/plan.md").is_file());
        assert!(cwd.join(PLANNING_DIR).join("detail/02.md").is_file());
        assert!(cwd.join(PLANNING_DIR).join("detail").exists());
    }

    #[test]
    fn series_config_beats_attribution_and_both_modes_agree() {
        let tmp = scaffold();
        let cwd = tmp.path();
        add_series_cfg(cwd, "\nseries:\n  perf: residual\n");
        register(cwd, "12", None);
        // A perf log WITH a task edge: the config must beat the edge.
        write_doc(cwd, "performance/PERF_01.md", "12", "");
        let full = plan_moves(cwd, &Schema::load(cwd).unwrap(), &args(true, false)).unwrap();
        let explicit = plan_moves(
            cwd,
            &Schema::load(cwd).unwrap(),
            &args_doc(true, "performance/PERF_01.md"),
        )
        .unwrap();
        let f = full
            .iter()
            .find(|m| m.source == "performance/PERF_01.md")
            .unwrap();
        let e = explicit
            .iter()
            .find(|m| m.source == "performance/PERF_01.md")
            .unwrap();
        assert_eq!(f.target, "docs/performance/PERF_01.md");
        assert_eq!(f.note, "residual");
        // The plan/apply invariant: same doc, same destination, same note —
        // the full-scope run (label by type name) and the --doc run (label
        // by directory) agree, and apply consumes the very same rows.
        assert_eq!(e.target, f.target);
        assert_eq!(e.note, f.note);
        // Apply lands it exactly where the plan said.
        run(cwd, &Schema::load(cwd).unwrap(), &args(false, true)).unwrap();
        assert!(cwd
            .join(PLANNING_DIR)
            .join("docs/performance/PERF_01.md")
            .is_file());
        assert!(!cwd
            .join(PLANNING_DIR)
            .join("performance/PERF_01.md")
            .exists());
    }

    #[test]
    fn without_series_config_the_heuristic_decides_in_both_modes() {
        let tmp = scaffold();
        let cwd = tmp.path();
        strip_series_cfg(cwd);
        register(cwd, "12", None);
        write_doc(cwd, "performance/PERF_01.md", "12", "");
        let full = plan_moves(cwd, &Schema::load(cwd).unwrap(), &args(true, false)).unwrap();
        let explicit = plan_moves(
            cwd,
            &Schema::load(cwd).unwrap(),
            &args_doc(true, "performance/PERF_01.md"),
        )
        .unwrap();
        let f = full
            .iter()
            .find(|m| m.source == "performance/PERF_01.md")
            .unwrap();
        let e = explicit
            .iter()
            .find(|m| m.source == "performance/PERF_01.md")
            .unwrap();
        // No config: the retired constant no longer forces residual by type
        // name; both modes run the attribution heuristic and agree.
        assert_eq!(f.target, "tasks/12/plan.md");
        assert_eq!(f.note, "ok");
        assert_eq!(e.target, f.target);
        assert_eq!(e.note, f.note);
    }

    #[test]
    fn landed_residual_docs_keep_their_series_and_are_already() {
        let tmp = scaffold();
        let cwd = tmp.path();
        add_series_cfg(cwd, "\nseries:\n  perf: residual\n");
        register(cwd, "12", None);
        // The log already sits at its residual landing and carries a task
        // edge: the config keeps it residual (config beats the edge) and
        // the plan reports it as already there — no churn, no `docs/docs/`.
        write_doc(cwd, "docs/performance/PERF_01.md", "12", "");
        let moves = plan_moves(
            cwd,
            &Schema::load(cwd).unwrap(),
            &args_doc(true, "docs/performance/PERF_01.md"),
        )
        .unwrap();
        let m = moves
            .iter()
            .find(|m| m.source == "docs/performance/PERF_01.md")
            .unwrap();
        assert_eq!(m.series, "performance");
        assert_eq!(m.target, "docs/performance/PERF_01.md");
        assert_eq!(m.note, "already");
        // Apply is a no-op on a landed doc.
        run(
            cwd,
            &Schema::load(cwd).unwrap(),
            &RelocateArgs {
                plan: false,
                apply: true,
                series: None,
                docs: vec!["docs/performance/PERF_01.md"],
                json: false,
                no_verify: false,
            },
        )
        .unwrap();
        assert!(cwd
            .join(PLANNING_DIR)
            .join("docs/performance/PERF_01.md")
            .is_file());
    }

    #[test]
    fn explicit_doc_changes_log_maps_to_the_archive_root() {
        let tmp = scaffold();
        let cwd = tmp.path();
        // Two tasks reference the same delta log: the attribution heuristic
        // calls it ambiguous and apply would skip it. The root mapping must
        // fire for explicit --doc paths too.
        register(cwd, "12", Some("detail/CHANGES.md"));
        register(cwd, "13", Some("detail/CHANGES.md"));
        // The fresh scaffold's root CHANGES.md steps aside so the move has
        // somewhere to land.
        std::fs::remove_file(cwd.join(PLANNING_DIR).join("CHANGES.md")).ok();
        let log = cwd.join(PLANNING_DIR).join("detail").join("CHANGES.md");
        std::fs::create_dir_all(log.parent().unwrap()).unwrap();
        std::fs::write(log, "# C\n").unwrap();
        let moves = plan_moves(
            cwd,
            &Schema::load(cwd).unwrap(),
            &args_doc(true, "detail/CHANGES.md"),
        )
        .unwrap();
        let m = moves
            .iter()
            .find(|m| m.source == "detail/CHANGES.md")
            .unwrap();
        assert_eq!(m.note, "changes");
        assert_eq!(m.target, "CHANGES.md");
        // Apply lands the single doc at the archive root.
        run(
            cwd,
            &Schema::load(cwd).unwrap(),
            &RelocateArgs {
                plan: false,
                apply: true,
                series: None,
                docs: vec!["detail/CHANGES.md"],
                json: false,
                no_verify: false,
            },
        )
        .unwrap();
        assert!(cwd.join(PLANNING_DIR).join("CHANGES.md").is_file());
        assert!(!cwd.join(PLANNING_DIR).join("detail/CHANGES.md").exists());
    }
}
