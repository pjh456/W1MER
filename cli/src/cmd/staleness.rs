//! `w1mer staleness`: the three verification lists.
//!
//! The make model: a document is the goal, its `anchors` are the dependencies
//! and `verified_at` is the last verification timestamp. A doc goes stale
//! when the code it anchors to moves and nobody re-checked it. Three lists:
//!
//! - **structural dead** — the `orphans` verdict: no edge to an open task.
//! - **anchor dead** — an anchor's file is gone from the tree, or its symbol
//!   is no longer in the file.
//! - **suspicious** — anchors changed after `verified_at` and more than
//!   `schema.staleness.batches` batch boundaries (default 3, counted from the
//!   nested repo's `batch-start:`/`batch-end:` commits) have passed.
//!   A doc with an empty `verified_at` never lands here: it is 未赋锚
//!   (never anchored/verified) and reported as its own count.
//!
//! `--touched` narrows the question to one batch: the files changed in its
//! `base..end` range intersected with every doc's anchors — the reviewer's
//! input. `--touch <doc>` stamps the doc's `verified_at` with the current
//! HEAD short hash (the reviewer's "still valid" verdict) and commits the
//! archive.

use anyhow::{bail, Result};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::OnceLock;

use super::build::build_inner_quiet;
use super::series::collect_files;
use crate::frontmatter;
use crate::git::Git;
use crate::schema::Schema;
use crate::util::PLANNING_DIR;
use crate::wstore;

pub struct StalenessArgs {
    /// Print the three lists (the default when no other mode is given).
    pub report: bool,
    /// Only the docs the batch's base..end range touches (reviewer input).
    pub touched: bool,
    /// Stamp a doc's verified_at with the current HEAD short hash.
    pub touch: Option<String>,
    /// Machine-readable output.
    pub json: bool,
}

pub fn run(cwd: &Path, schema: &Schema, args: &StalenessArgs) -> Result<()> {
    if let Some(doc) = &args.touch {
        return touch(cwd, doc);
    }
    if args.touched {
        return touched(cwd, schema, args.json);
    }
    report(cwd, schema, args.json)
}

// ---------------------------------------------------------------------------
// Documents and anchors
// ---------------------------------------------------------------------------

/// One series document as the staleness scan sees it.
struct DocRow {
    /// `.w1mer/`-relative path.
    rel: String,
    anchors: String,
    verified_at: String,
}

fn all_docs(cwd: &Path, schema: &Schema) -> Result<Vec<DocRow>> {
    let root = cwd.join(PLANNING_DIR);
    let mut out = Vec::new();
    for (name, tdef) in schema.ordered_types() {
        if name == "task" {
            continue;
        }
        for (_id, path) in collect_files(cwd, tdef)? {
            let meta = frontmatter::read_meta(&path)?;
            let rel = path
                .strip_prefix(&root)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            out.push(DocRow {
                rel,
                anchors: frontmatter::get(&meta, "anchors").unwrap_or("").to_string(),
                verified_at: frontmatter::get(&meta, "verified_at")
                    .unwrap_or("")
                    .to_string(),
            });
        }
    }
    // Task-side documents: the slot files carry the same frontmatter
    // contract when they have one, so they join the staleness scan.
    for sc in crate::cmd::sidecar::walk_all(cwd) {
        let meta = frontmatter::read_meta(&sc.path)?;
        out.push(DocRow {
            rel: sc.rel,
            anchors: frontmatter::get(&meta, "anchors").unwrap_or("").to_string(),
            verified_at: frontmatter::get(&meta, "verified_at")
                .unwrap_or("")
                .to_string(),
        });
    }
    Ok(out)
}

/// The `anchors` field: comma-separated `path:symbol` or bare `path`.
fn parse_anchors(raw: &str) -> Vec<(String, Option<String>)> {
    raw.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| match s.split_once(':') {
            Some((p, sym)) => (p.trim().to_string(), Some(sym.trim().to_string())),
            None => (s.to_string(), None),
        })
        .collect()
}

/// A symbol the cold-start extractor would have produced.
fn sym_recognizable(sym: &str) -> bool {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    RE.get_or_init(|| regex::Regex::new(r"^[A-Za-z_][\w:]*$").unwrap())
        .is_match(sym)
}

/// The anchors of one doc that no longer hold: a missing file, or a symbol
/// that is no longer in the file. `cache` keeps file reads to one per path.
fn dead_anchors(
    cwd: &Path,
    anchors: &[(String, Option<String>)],
    cache: &mut BTreeMap<String, Option<String>>,
) -> Vec<String> {
    let mut out = Vec::new();
    for (path, sym) in anchors {
        let file = cwd.join(path);
        if !file.is_file() {
            out.push(format!("{path} (missing)"));
            continue;
        }
        // An unrecognizable symbol carries no checkable claim: the file
        // existence is the whole verdict.
        let Some(sym) = sym.as_deref().filter(|s| sym_recognizable(s)) else {
            continue;
        };
        // `Vm::run` lives or dies with its last segment: that is the token
        // the file must still contain.
        let seg = sym.rsplit("::").next().unwrap_or(sym);
        let text = cache
            .entry(path.clone())
            .or_insert_with(|| std::fs::read_to_string(&file).ok())
            .clone();
        let Some(text) = text else {
            out.push(format!("{path} (unreadable)"));
            continue;
        };
        let present = regex::Regex::new(&format!(r"\b{}\b", regex::escape(seg)))
            .map(|re| re.is_match(&text))
            .unwrap_or(false);
        if !present {
            out.push(format!("{path}:{sym} (symbol gone)"));
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Git history: what changed since `verified_at`, how many batches passed
// ---------------------------------------------------------------------------

/// How `verified_at` maps onto the git history: the log range argument and
/// the date the nested-repo batch count starts from.
struct Since {
    range: Vec<String>,
    date: String,
}

fn resolve_since(cwd: &Path, verified_at: &str) -> Option<Since> {
    // A date (the cold-start stamp): everything since that day.
    if verified_at.len() >= 10
        && verified_at.starts_with(|c: char| c.is_ascii_digit())
        && verified_at.as_bytes()[4] == b'-'
    {
        let date = verified_at[..10].to_string();
        return Some(Since {
            range: vec![format!("--since={date}")],
            date,
        });
    }
    // A commit hash (the `--touch` stamp): the range from it to HEAD, and
    // its commit date for the batch count.
    if (7..=40).contains(&verified_at.len()) && verified_at.chars().all(|c| c.is_ascii_hexdigit()) {
        let git = Git::new(cwd);
        let full = git
            .run(&[
                "rev-parse",
                "--verify",
                &format!("{verified_at}^{{commit}}"),
            ])
            .ok()?
            .trim()
            .to_string();
        let date = git
            .run(&["show", "-s", "--format=%cI", &full])
            .ok()?
            .trim()
            .chars()
            .take(10)
            .collect();
        return Some(Since {
            range: vec![format!("{full}..HEAD")],
            date,
        });
    }
    None
}

/// Whether any anchor file has a git change since `since`.
fn anchors_changed(cwd: &Path, since: &Since, paths: &[String]) -> bool {
    let git = Git::new(cwd);
    let mut args = vec!["log".to_string(), "--format=%H".to_string()];
    args.extend(since.range.iter().cloned());
    args.push("--".to_string());
    args.extend(paths.iter().cloned());
    match git.run_owned(&args) {
        Ok(out) => !out.trim().is_empty(),
        // A repo without history (fresh init) has nothing to compare.
        Err(_) => false,
    }
}

/// Batch boundaries in the nested repo since `date`: the `batch-start:` /
/// `batch-end:` commits `batch-start`/`batch-end` leave there.
fn batches_since(cwd: &Path, date: &str) -> usize {
    let dir = cwd.join(PLANNING_DIR);
    if !dir.join(".git").exists() {
        return 0;
    }
    let git = Git::new(&dir);
    let out = git
        .run(&["log", &format!("--since={date}"), "--format=%s"])
        .unwrap_or_default();
    out.lines()
        .filter(|l| l.starts_with("batch-start:") || l.starts_with("batch-end:"))
        .count()
}

// ---------------------------------------------------------------------------
// --report
// ---------------------------------------------------------------------------

pub struct StalenessReport {
    /// Structurally dead docs (the `orphans` verdict).
    pub structural: Vec<String>,
    /// `(rel, dead anchor details)`.
    pub anchor_dead: Vec<(String, Vec<String>)>,
    /// `(rel, verified_at, batches since)`.
    pub suspicious: Vec<(String, String, usize)>,
    /// Docs with an empty `verified_at` (never anchored/verified).
    pub unanchored: Vec<String>,
    pub threshold: usize,
}

pub fn scan(cwd: &Path, schema: &Schema) -> Result<StalenessReport> {
    let threshold = schema.staleness.batches;
    let structural = super::orphans::compute(cwd, schema)?
        .into_iter()
        .map(|d| d.rel)
        .collect();
    let docs = all_docs(cwd, schema)?;
    let mut anchor_dead = Vec::new();
    let mut suspicious = Vec::new();
    let mut unanchored = Vec::new();
    let mut cache: BTreeMap<String, Option<String>> = BTreeMap::new();
    for d in &docs {
        // 未赋锚: no verification timestamp, nothing to be stale against.
        if d.verified_at.is_empty() {
            unanchored.push(d.rel.clone());
            continue;
        }
        let anchors = parse_anchors(&d.anchors);
        if anchors.is_empty() {
            continue;
        }
        let dead = dead_anchors(cwd, &anchors, &mut cache);
        if !dead.is_empty() {
            anchor_dead.push((d.rel.clone(), dead));
            continue;
        }
        let Some(since) = resolve_since(cwd, &d.verified_at) else {
            continue;
        };
        let paths: Vec<String> = anchors.into_iter().map(|(p, _)| p).collect();
        if anchors_changed(cwd, &since, &paths) {
            let batches = batches_since(cwd, &since.date);
            if batches > threshold {
                suspicious.push((d.rel.clone(), d.verified_at.clone(), batches));
            }
        }
    }
    Ok(StalenessReport {
        structural,
        anchor_dead,
        suspicious,
        unanchored,
        threshold,
    })
}

fn report(cwd: &Path, schema: &Schema, json: bool) -> Result<()> {
    // The lists are graph- and tree-based: refresh the graph first.
    build_inner_quiet(cwd, schema)?;
    let r = scan(cwd, schema)?;
    if json {
        let out = serde_json::json!({
            "threshold": r.threshold,
            "structural_dead": r.structural.iter().map(|rel| format!("{PLANNING_DIR}/{rel}")).collect::<Vec<_>>(),
            "anchor_dead": r.anchor_dead.iter().map(|(rel, dead)| serde_json::json!({
                "path": format!("{PLANNING_DIR}/{rel}"),
                "dead": dead,
            })).collect::<Vec<_>>(),
            "suspicious": r.suspicious.iter().map(|(rel, at, batches)| serde_json::json!({
                "path": format!("{PLANNING_DIR}/{rel}"),
                "verified_at": at,
                "batches": batches,
            })).collect::<Vec<_>>(),
            "unanchored": r.unanchored.iter().map(|rel| format!("{PLANNING_DIR}/{rel}")).collect::<Vec<_>>(),
        });
        println!("{}", serde_json::to_string_pretty(&out)?);
        return Ok(());
    }
    println!(
        "staleness report: {} structural dead, {} anchor dead, {} suspicious, {} unanchored (threshold {} batches)",
        r.structural.len(),
        r.anchor_dead.len(),
        r.suspicious.len(),
        r.unanchored.len(),
        r.threshold
    );
    for rel in &r.structural {
        println!("  structural  {PLANNING_DIR}/{rel}");
    }
    for (rel, dead) in &r.anchor_dead {
        println!("  anchor-dead {PLANNING_DIR}/{rel}  ({})", dead.join("; "));
    }
    for (rel, at, batches) in &r.suspicious {
        println!("  suspicious  {PLANNING_DIR}/{rel}  (verified_at {at}, {batches} batches)");
    }
    Ok(())
}

/// Anchor-dead docs whose `verified_at` is more than `threshold` batches old:
/// nobody has touched them in time. Read-only (doctor's backstop).
pub fn unprocessed_anchor_dead(cwd: &Path, schema: &Schema) -> Vec<(String, usize)> {
    let threshold = schema.staleness.batches;
    let mut out = Vec::new();
    let Ok(docs) = all_docs(cwd, schema) else {
        return out;
    };
    let mut cache: BTreeMap<String, Option<String>> = BTreeMap::new();
    for d in &docs {
        let anchors = parse_anchors(&d.anchors);
        if anchors.is_empty() || d.verified_at.is_empty() {
            continue;
        }
        if dead_anchors(cwd, &anchors, &mut cache).is_empty() {
            continue;
        }
        let Some(since) = resolve_since(cwd, &d.verified_at) else {
            continue;
        };
        let batches = batches_since(cwd, &since.date);
        if batches > threshold {
            out.push((d.rel.clone(), batches));
        }
    }
    out
}

// ---------------------------------------------------------------------------
// --touched
// ---------------------------------------------------------------------------

struct TouchedOut {
    task: String,
    range: String,
    changed: usize,
    /// `(rel, matched anchor paths)`.
    hits: Vec<(String, Vec<String>)>,
}

fn touched_scan(cwd: &Path, schema: &Schema) -> Result<Option<TouchedOut>> {
    let st = crate::state::load(cwd)?;
    // The current batch when it has a recorded end; else the most recently
    // ended one — the reviewer reviews the batch that just finished, and a
    // new batch may already be open.
    let chosen: Option<(String, crate::state::TaskEntry)> = st
        .current
        .as_ref()
        .and_then(|c| st.tasks.get(c).map(|e| (c.clone(), e.clone())))
        .filter(|(_, e)| e.base.is_some() && e.end.is_some())
        .or_else(|| {
            st.tasks
                .iter()
                .filter(|(_, e)| e.base.is_some() && e.end.is_some())
                .max_by_key(|(_, e)| e.ended.clone().unwrap_or_default())
                .map(|(id, e)| (id.clone(), e.clone()))
        });
    let Some((task, entry)) = chosen else {
        return Ok(None);
    };
    let git = Git::new(cwd);
    let range = format!(
        "{}..{}",
        entry.base.clone().unwrap(),
        entry.end.clone().unwrap()
    );
    let out = git.run(&["diff", "--name-only", &range, "--", "."])?;
    let changed: BTreeSet<String> = out.lines().map(str::to_string).collect();
    let docs = all_docs(cwd, schema)?;
    let mut hits = Vec::new();
    for d in &docs {
        let matched: Vec<String> = parse_anchors(&d.anchors)
            .into_iter()
            .map(|(p, _)| p)
            .filter(|p| changed.contains(p))
            .collect();
        if !matched.is_empty() {
            hits.push((d.rel.clone(), matched));
        }
    }
    Ok(Some(TouchedOut {
        task,
        range,
        changed: changed.len(),
        hits,
    }))
}

fn touched(cwd: &Path, schema: &Schema, json: bool) -> Result<()> {
    let out = touched_scan(cwd, schema)?;
    let Some(out) = out else {
        println!("staleness touched: no batch with a base..end range yet");
        return Ok(());
    };
    if json {
        let payload = serde_json::json!({
            "task": out.task,
            "range": out.range,
            "changed_files": out.changed,
            "docs": out.hits.iter().map(|(rel, matched)| serde_json::json!({
                "path": format!("{PLANNING_DIR}/{rel}"),
                "anchors": matched,
            })).collect::<Vec<_>>(),
        });
        println!("{}", serde_json::to_string_pretty(&payload)?);
        return Ok(());
    }
    println!(
        "staleness touched: {} doc(s) in batch {} ({} changed file(s))",
        out.hits.len(),
        out.range,
        out.changed
    );
    for (rel, matched) in &out.hits {
        println!("  {PLANNING_DIR}/{rel}  ({})", matched.join(", "));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// --touch
// ---------------------------------------------------------------------------

fn touch(cwd: &Path, doc: &str) -> Result<()> {
    let root = cwd.join(PLANNING_DIR);
    let rel = doc.strip_prefix(".w1mer/").unwrap_or(doc);
    let path = root.join(rel);
    if !path.is_file() {
        bail!("doc not found: {doc} (expected under {PLANNING_DIR}/)");
    }
    let git = Git::new(cwd);
    let head = git.head()?;
    let short = git.short(&head);
    let (mut meta, body) = frontmatter::read(&path)?;
    frontmatter::set(&mut meta, "verified_at", &short);
    frontmatter::write(&path, &meta, &body)?;
    wstore::commit_paths(cwd, &format!("staleness: touch {rel}"), &[path]);
    println!("touched {PLANNING_DIR}/{rel}  (verified_at {short})");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cmd::batch_cmds::{run_batch_start, run_role_join, StartArgs};
    use crate::state::{mark_role_done, BatchType};

    fn git(cwd: &Path, args: &[&str]) {
        let st = std::process::Command::new("git")
            .args(args)
            .current_dir(cwd)
            .status()
            .unwrap();
        assert!(st.success(), "git {args:?} failed");
    }

    fn write(cwd: &Path, rel: &str, text: &str) {
        let p = cwd.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }

    fn doc(id: &str, task: &str, title: &str, anchors: &str, verified_at: &str) -> String {
        format!(
            "---\nid: '{id}'\ntask: {task}\nstate: active\ntitle: {title}\nanchors: {anchors}\nverified_at: {verified_at}\n---\n# {title}\n"
        )
    }

    /// A project with an outer git repo, two anchor files committed, and the
    /// archive initialized.
    fn scaffold() -> tempfile::TempDir {
        let tmp = tempfile::tempdir().unwrap();
        let cwd = tmp.path();
        git(cwd, &["init", "-q"]);
        git(cwd, &["config", "user.email", "t@example.invalid"]);
        git(cwd, &["config", "user.name", "test"]);
        crate::cmd::init::run(cwd).unwrap();
        write(cwd, "crates/demo/src/lib.rs", "pub fn keep() {}\n");
        write(cwd, "crates/demo/src/gone.rs", "pub fn vanishing() {}\n");
        git(cwd, &["add", "crates"]);
        git(cwd, &["commit", "-qm", "sources"]);
        tmp
    }

    /// Four batch boundaries in the nested repo (all today, all after 2020).
    fn four_batches(cwd: &Path) {
        // The batch tasks need task files: a frontmatter `task` that names
        // no file is a ghost and counts as closed.
        for id in ["01", "02", "03", "04"] {
            crate::cmd::roadmap_cmds::run_set_task(
                cwd,
                &Schema::load(cwd).unwrap(),
                &crate::cmd::roadmap_cmds::SetTaskArgs {
                    id,
                    state: None,
                    effect: None,
                    section: None,
                    register_if_missing: true,
                    title: Some("任务"),
                    doc: None,
                    auto_close: true,
                    goal: None,
                    acceptance: Vec::new(),
                },
            )
            .unwrap();
        }
        for id in ["01", "02", "03", "04"] {
            run_batch_start(
                cwd,
                &Schema::load(cwd).unwrap(),
                &StartArgs {
                    task: id,
                    kind: BatchType::Main,
                    allow_dirty: true,
                    skip_gates: true,
                },
            )
            .unwrap();
            for role in ["reviewer", "implementer", "explorer"] {
                run_role_join(cwd, id, role).unwrap();
                // The done-based gate needs the role finished before the
                // next batch-start passes.
                mark_role_done(cwd, id, role);
            }
        }
    }

    #[test]
    fn three_lists_split_correctly() {
        let tmp = scaffold();
        let cwd = tmp.path();
        four_batches(cwd);
        // 01: anchors fine, verified in the future -> untouched.
        write(
            cwd,
            ".w1mer/detail/01.md",
            &doc(
                "01",
                "'04'",
                "未动",
                "crates/demo/src/lib.rs",
                "'2099-01-01'",
            ),
        );
        // 02: its anchor file is deleted from the tree.
        write(
            cwd,
            ".w1mer/detail/02.md",
            &doc(
                "02",
                "''",
                "锚死",
                "crates/demo/src/gone.rs",
                "'2099-01-01'",
            ),
        );
        // 03: the file lives, the symbol does not.
        write(
            cwd,
            ".w1mer/detail/03.md",
            &doc(
                "03",
                "''",
                "符号死",
                "crates/demo/src/lib.rs:vapor",
                "'2099-01-01'",
            ),
        );
        // 04: anchors changed after verified_at (2020) and 4 batches passed.
        write(
            cwd,
            ".w1mer/detail/04.md",
            &doc(
                "04",
                "'04'",
                "可疑",
                "crates/demo/src/lib.rs",
                "'2020-01-01'",
            ),
        );
        // 05: no verified_at -> 未赋锚.
        write(
            cwd,
            ".w1mer/detail/05.md",
            &doc("05", "''", "未赋锚", "", "''"),
        );
        std::fs::remove_file(cwd.join("crates/demo/src/gone.rs")).unwrap();
        build_inner_quiet(cwd, &Schema::load(cwd).unwrap()).unwrap();

        let r = scan(cwd, &Schema::load(cwd).unwrap()).unwrap();
        // Docs 02/03/05 link to no task: structurally dead. 01/04 name open
        // task 04 through their frontmatter.
        assert_eq!(
            r.structural,
            vec!["detail/02.md", "detail/03.md", "detail/05.md"]
        );
        let dead_rels: Vec<&str> = r.anchor_dead.iter().map(|(rel, _)| rel.as_str()).collect();
        assert_eq!(dead_rels, vec!["detail/02.md", "detail/03.md"]);
        assert_eq!(
            r.anchor_dead[0].1,
            vec!["crates/demo/src/gone.rs (missing)"]
        );
        assert_eq!(
            r.anchor_dead[1].1,
            vec!["crates/demo/src/lib.rs:vapor (symbol gone)"]
        );
        assert_eq!(
            r.suspicious,
            vec![("detail/04.md".to_string(), "2020-01-01".to_string(), 4usize)]
        );
        assert_eq!(r.unanchored, vec!["detail/05.md"]);
        assert_eq!(r.threshold, 3);

        // The threshold is schema-configurable: raise it past 4 batches and
        // nothing is suspicious.
        let schema_path = cwd.join(".w1mer/schema.yaml");
        let mut text = std::fs::read_to_string(&schema_path).unwrap();
        text.push_str("\nstaleness:\n  batches: 100\n");
        std::fs::write(&schema_path, text).unwrap();
        let r = scan(cwd, &Schema::load(cwd).unwrap()).unwrap();
        assert!(r.suspicious.is_empty());
        assert_eq!(r.threshold, 100);
    }

    #[test]
    fn touched_intersects_the_batch_range_with_the_anchors() {
        let tmp = scaffold();
        let cwd = tmp.path();
        four_batches(cwd);
        // The anchor file changes after batch 04 started; closing 04 (via
        // batch 05) records that commit as its end.
        write(
            cwd,
            "crates/demo/src/lib.rs",
            "pub fn keep() {}\npub fn added() {}\n",
        );
        git(cwd, &["add", "crates"]);
        git(cwd, &["commit", "-qm", "change lib"]);
        write(
            cwd,
            ".w1mer/detail/01.md",
            &doc(
                "01",
                "'04'",
                "触碰",
                "crates/demo/src/lib.rs",
                "'2099-01-01'",
            ),
        );
        run_batch_start(
            cwd,
            &Schema::load(cwd).unwrap(),
            &StartArgs {
                task: "05",
                kind: BatchType::Main,
                allow_dirty: true,
                skip_gates: true,
            },
        )
        .unwrap();
        for role in ["reviewer", "implementer", "explorer"] {
            run_role_join(cwd, "05", role).unwrap();
        }

        let out = touched_scan(cwd, &Schema::load(cwd).unwrap())
            .unwrap()
            .unwrap();
        // Batch 04 is the most recently ended one: base = sources, end = the
        // lib.rs change. The doc anchors that file.
        assert_eq!(out.task, "04");
        assert!(out
            .hits
            .iter()
            .any(|(rel, m)| rel == "detail/01.md"
                && m == &vec!["crates/demo/src/lib.rs".to_string()]));
    }

    #[test]
    fn touch_stamps_the_head_short_hash_and_commits() {
        let tmp = scaffold();
        let cwd = tmp.path();
        four_batches(cwd);
        write(
            cwd,
            ".w1mer/detail/01.md",
            &doc("01", "'04'", "戳", "crates/demo/src/lib.rs", "'2020-01-01'"),
        );
        build_inner_quiet(cwd, &Schema::load(cwd).unwrap()).unwrap();

        run(
            cwd,
            &Schema::load(cwd).unwrap(),
            &StalenessArgs {
                report: false,
                touched: false,
                touch: Some("detail/01.md".to_string()),
                json: false,
            },
        )
        .unwrap();

        let (meta, _) = frontmatter::read(&cwd.join(".w1mer/detail/01.md")).unwrap();
        let head = Git::new(cwd).head().unwrap();
        assert_eq!(
            frontmatter::get(&meta, "verified_at"),
            Some(Git::new(cwd).short(&head).as_str())
        );
        let log = std::process::Command::new("git")
            .args(["log", "--format=%s"])
            .current_dir(cwd.join(".w1mer"))
            .output()
            .unwrap();
        assert!(String::from_utf8_lossy(&log.stdout).contains("staleness: touch detail/01.md"));
    }

    #[test]
    fn verified_at_forms_resolve() {
        let tmp = scaffold();
        let cwd = tmp.path();
        // A date stamp resolves to a --since range.
        let since = resolve_since(cwd, "2026-12-01").unwrap();
        assert_eq!(since.range, vec!["--since=2026-12-01".to_string()]);
        assert_eq!(since.date, "2026-12-01");
        // A hash stamp resolves to the range from it to HEAD + its date.
        let head = Git::new(cwd).head().unwrap();
        let since = resolve_since(cwd, &Git::new(cwd).short(&head)).unwrap();
        assert_eq!(since.range.len(), 1);
        assert!(since.range[0].ends_with("..HEAD"));
        assert_eq!(since.date.len(), 10);
        // Anything else resolves to nothing.
        assert!(resolve_since(cwd, "not-a-stamp").is_none());
    }
}
