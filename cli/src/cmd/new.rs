//! `new`: create a roadmap row or a typed detail document.

use anyhow::{bail, Result};
use std::path::Path;

use super::series::{body_for, collect_files, next_id, valid_state};
use super::sidecar;
use crate::frontmatter;
use crate::schema::Schema;
use crate::tasks;
use crate::util::{slugify, PLANNING_DIR};
use crate::wstore;

/// Title budget: one conclusion-style line; the details belong in the doc.
/// Same limit the retitle contract and `roadmap trim` enforce.
const TITLE_MAX_CHARS: usize = 80;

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
    if sidecar::ROLES.contains(&args.kind) {
        return new_sidecar(cwd, schema, args);
    }
    if let Some(title) = args.title {
        let n = title.chars().count();
        if n > TITLE_MAX_CHARS {
            bail!(
                "title is {n} chars (max {TITLE_MAX_CHARS}); \
                 一句话结论进标题，细节写进 Doc 文档"
            );
        }
    }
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
    // The six-field contract: every series document carries id, task, state,
    // title, anchors and verified_at. `anchors`/`verified_at` start empty;
    // the slug is not part of the filename anymore (pure-id names), the
    // title lives in frontmatter.
    let mut meta: frontmatter::Meta = vec![
        ("id".into(), nid.clone()),
        ("task".into(), args.parent.unwrap_or("").to_string()),
        ("state".into(), state.clone()),
        ("title".into(), title.clone()),
        ("anchors".into(), String::new()),
        ("verified_at".into(), String::new()),
    ];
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
    let mut touched = vec![path.clone()];
    if tdef.links_to_task_doc(args.kind) {
        if let Some(parent) = args.parent {
            if let Some(task_path) = link_parent_doc(cwd, parent, &path)? {
                touched.push(task_path);
            }
        }
    }
    let rel = path.strip_prefix(cwd).unwrap_or(&path);
    println!("created {}  (id={nid})", rel.display());
    wstore::commit_paths(cwd, &new_message(args.kind, &nid, args.parent), &touched);
    Ok(())
}

/// `<verb>: <object> <change>` — the nested repo's machine-generated message.
fn new_message(kind: &str, nid: &str, parent: Option<&str>) -> String {
    match parent {
        Some(p) => format!("new: {kind} {nid} (parent {p})"),
        None => format!("new: {kind} {nid}"),
    }
}

/// A task-side document (`plan` / `review` / `results`) in the task's own
/// directory: `tasks/<task>/plan.md`, and `plan-2.md`, `plan-3.md`, ... for
/// further copies of the same role.
///
/// Steps:
///
/// - the parent task must exist in the live `tasks/` tree;
/// - the skeleton comes from the role's template (schema `doc_templates`
///   override, built-in otherwise) and is validated against it before the
///   write, so a broken project override fails here with exact positions;
/// - a `plan` fills the task's empty `doc` field, the same convenience the
///   detail series gets via `link_to_task_doc`.
fn new_sidecar(cwd: &Path, schema: &Schema, args: &NewArgs<'_>) -> Result<()> {
    let parent = args.parent.ok_or_else(|| {
        anyhow::anyhow!(
            "a task-side {} needs --parent <task> (it lands in tasks/<task>/)",
            args.kind
        )
    })?;
    let _guard = crate::state::lock(cwd)?;
    let Some(mut task) = tasks::load_one(cwd, parent)? else {
        bail!("task {parent} not found in tasks/");
    };
    let task_dir = tasks::tree_under(&tasks::dir(cwd), &task.id);
    std::fs::create_dir_all(&task_dir)?;
    let tpl = sidecar::template_for(schema, args.kind);
    let body = sidecar::skeleton(args.kind, &tpl);
    let violations = sidecar::validate(&body, &tpl);
    if !violations.is_empty() {
        bail!(
            "template for {} produced an invalid skeleton: {}",
            args.kind,
            violations
                .iter()
                .map(|v| v.to_string())
                .collect::<Vec<_>>()
                .join("; ")
        );
    }
    let path = sidecar::next_slot(&task_dir, args.kind);
    std::fs::write(&path, &body)?;
    let mut touched = vec![path.clone()];
    let rel = path
        .strip_prefix(cwd)
        .unwrap_or(&path)
        .to_string_lossy()
        .replace('\\', "/");
    println!("created {rel}  (task {parent})",);
    if args.kind == "plan" {
        let current = task.doc.trim();
        if current.is_empty() || current == "—" || current == "-" {
            task.doc = rel.clone();
            tasks::save(cwd, &task)?;
            touched.push(tasks::file_for(cwd, &task.id));
            println!("linked task {parent} doc -> {rel}");
        }
    }
    wstore::commit_paths(cwd, &format!("new: {} {parent}", args.kind), &touched);
    Ok(())
}

/// Point a task's empty `doc` field at the detail card just created for it.
///
/// The explorer runs `new detail --parent <task>` but often forgets the second
/// `set task --doc` call, leaving a readiness-backlog warning in `doctor`.
fn link_parent_doc(cwd: &Path, task: &str, path: &Path) -> Result<Option<std::path::PathBuf>> {
    let Some(mut t) = tasks::load_one(cwd, task)? else {
        return Ok(None);
    };
    let current = t.doc.trim();
    if !current.is_empty() && current != "—" && current != "-" {
        return Ok(None);
    }
    let rel = path
        .strip_prefix(cwd.join(PLANNING_DIR))
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/");
    t.doc = rel.clone();
    tasks::save(cwd, &t)?;
    let saved = tasks::file_for(cwd, &t.id);
    println!("linked task {task} doc -> {rel}");
    Ok(Some(saved))
}

fn new_task(cwd: &Path, schema: &Schema, args: &NewArgs<'_>) -> Result<()> {
    let _guard = crate::state::lock(cwd)?;
    // Archived ids and the legacy table files still occupy numbers: never
    // reissue one.
    let ids = tasks::known_ids(cwd);
    let nid = tasks::next_task_id(&ids, args.parent);
    if ids.contains(&nid) {
        bail!("task {nid} already exists");
    }
    let section = args
        .section
        .map(str::to_string)
        .or_else(|| {
            // A child belongs in its parent's section, so walk the parent
            // and its ancestor prefixes until one resolves.
            let mut id = args.parent?;
            loop {
                if let Ok(Some(t)) = tasks::load_one(cwd, id) {
                    if !t.section.is_empty() {
                        return Some(t.section);
                    }
                }
                let (ancestor, _) = id.rsplit_once('.')?;
                id = ancestor;
            }
        })
        .or_else(|| schema.default_str("new", "section"))
        .or_else(|| tasks::section_order(cwd).into_iter().next())
        .unwrap_or_else(|| "perf".to_string());
    let title = args
        .title
        .map(str::to_string)
        .unwrap_or_else(|| format!("task {nid}"));
    let doc = args.doc.unwrap_or("—");
    let task = tasks::Task::new(&nid, &section, &title, doc);
    tasks::save(cwd, &task)?;
    let path = tasks::file_for(cwd, &task.id);
    println!("added task {nid}: {title}  [{section}]");
    wstore::commit_paths(cwd, &new_message("task", &nid, args.parent), &[path]);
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

    #[test]
    fn new_detail_writes_a_pure_id_file_with_the_full_contract() {
        let tmp = scaffold();
        let cwd = tmp.path();
        let schema = Schema::load(cwd).unwrap();
        run_new(
            cwd,
            &schema,
            &NewArgs {
                kind: "detail",
                parent: Some("12"),
                title: Some("test262 方向根因分析"),
                doc: None,
                slug: None,
                domain: None,
                state: None,
                section: None,
            },
        )
        .unwrap();
        // Pure id: no slug in the filename.
        let path = cwd.join(".w1mer/detail/01.md");
        assert!(path.exists(), "expected {}", path.display());
        let (meta, body) = frontmatter::read(&path).unwrap();
        assert_eq!(frontmatter::get(&meta, "id"), Some("01"));
        assert_eq!(frontmatter::get(&meta, "task"), Some("12"));
        assert_eq!(frontmatter::get(&meta, "state"), Some("active"));
        assert_eq!(
            frontmatter::get(&meta, "title"),
            Some("test262 方向根因分析")
        );
        assert_eq!(frontmatter::get(&meta, "anchors"), Some(""));
        assert_eq!(frontmatter::get(&meta, "verified_at"), Some(""));
        assert!(!body.is_empty());
    }

    #[test]
    fn new_without_parent_still_carries_every_contract_field() {
        let tmp = scaffold();
        let cwd = tmp.path();
        let schema = Schema::load(cwd).unwrap();
        run_new(
            cwd,
            &schema,
            &NewArgs {
                kind: "bug",
                parent: None,
                title: Some("B1 引擎报错"),
                doc: None,
                slug: None,
                domain: None,
                state: None,
                section: None,
            },
        )
        .unwrap();
        let path = cwd.join(".w1mer/bug_reason/B001.md");
        assert!(path.exists(), "expected {}", path.display());
        let (meta, _) = frontmatter::read(&path).unwrap();
        for field in frontmatter::CONTRACT {
            assert!(
                frontmatter::get(&meta, field).is_some(),
                "missing contract field {field}"
            );
        }
        assert_eq!(frontmatter::get(&meta, "task"), Some(""));
    }

    #[test]
    fn new_sidecar_roles_land_in_the_task_directory_with_slots() {
        let tmp = scaffold();
        let cwd = tmp.path();
        let schema = Schema::load(cwd).unwrap();
        // Register the parent task, then create the three roles.
        run_set_task(
            cwd,
            &schema,
            &SetTaskArgs {
                id: "12",
                state: None,
                effect: None,
                section: None,
                register_if_missing: true,
                title: Some("任务十二"),
                doc: None,
                auto_close: false,
                goal: None,
                acceptance: Vec::new(),
            },
        )
        .unwrap();
        let args = |kind: &'static str| NewArgs {
            kind,
            parent: Some("12"),
            title: None,
            doc: None,
            slug: None,
            domain: None,
            state: None,
            section: None,
        };
        run_new(cwd, &Schema::load(cwd).unwrap(), &args("plan")).unwrap();
        run_new(cwd, &Schema::load(cwd).unwrap(), &args("review")).unwrap();
        run_new(cwd, &Schema::load(cwd).unwrap(), &args("results")).unwrap();
        // A second plan of the same task takes the numbered slot.
        run_new(cwd, &Schema::load(cwd).unwrap(), &args("plan")).unwrap();
        let dir = cwd.join(".w1mer/tasks/12");
        assert!(dir.join("plan.md").is_file());
        assert!(dir.join("plan-2.md").is_file());
        assert!(dir.join("review.md").is_file());
        assert!(dir.join("results.md").is_file());
        // The plan skeleton validates against the built-in template and
        // filled the task's empty doc field.
        let tpl = sidecar::template_for(&Schema::load(cwd).unwrap(), "plan");
        let text = std::fs::read_to_string(dir.join("plan.md")).unwrap();
        assert!(sidecar::validate(&text, &tpl).is_empty());
        let t = tasks::load_one(cwd, "12").unwrap().unwrap();
        assert_eq!(t.doc, ".w1mer/tasks/12/plan.md");
    }

    #[test]
    fn new_sidecar_needs_a_parent_and_rejects_unknown_tasks() {
        let tmp = scaffold();
        let cwd = tmp.path();
        let schema = Schema::load(cwd).unwrap();
        let err = run_new(
            cwd,
            &schema,
            &NewArgs {
                kind: "plan",
                parent: None,
                title: None,
                doc: None,
                slug: None,
                domain: None,
                state: None,
                section: None,
            },
        )
        .unwrap_err();
        assert!(err.to_string().contains("--parent"), "{err}");
        let err = run_new(
            cwd,
            &Schema::load(cwd).unwrap(),
            &NewArgs {
                kind: "plan",
                parent: Some("99"),
                title: None,
                doc: None,
                slug: None,
                domain: None,
                state: None,
                section: None,
            },
        )
        .unwrap_err();
        assert!(err.to_string().contains("99"), "{err}");
    }

    #[test]
    fn new_title_over_80_is_rejected_and_the_limit_passes() {
        let tmp = scaffold();
        let cwd = tmp.path();
        let schema = Schema::load(cwd).unwrap();
        let long = "题".repeat(81);
        let err = run_new(
            cwd,
            &schema,
            &NewArgs {
                kind: "detail",
                parent: None,
                title: Some(&long),
                doc: None,
                slug: None,
                domain: None,
                state: None,
                section: None,
            },
        )
        .unwrap_err();
        assert!(err.to_string().contains("80"), "{err}");
        let ok = "题".repeat(80);
        run_new(
            cwd,
            &schema,
            &NewArgs {
                kind: "detail",
                parent: None,
                title: Some(&ok),
                doc: None,
                slug: None,
                domain: None,
                state: None,
                section: None,
            },
        )
        .unwrap();
        assert!(cwd.join(".w1mer/detail/01.md").exists());
    }

    #[test]
    fn schema_doc_templates_replace_the_builtin_budgets() {
        let tmp = scaffold();
        let cwd = tmp.path();
        // A project-declared plan template: a 30-line total budget and one
        // section. The scaffold must be consumed, not the built-in 60.
        let schema_path = cwd.join(PLANNING_DIR).join("schema.yaml");
        let mut text = std::fs::read_to_string(&schema_path).unwrap();
        text.push_str(
            "\ndoc_templates:\n  plan:\n    total_lines: 30\n    sections:\n      - heading: 结论\n        max_lines: 3\n",
        );
        std::fs::write(&schema_path, text).unwrap();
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
                doc: None,
                auto_close: false,
                goal: None,
                acceptance: Vec::new(),
            },
        )
        .unwrap();
        run_new(
            cwd,
            &Schema::load(cwd).unwrap(),
            &NewArgs {
                kind: "plan",
                parent: Some("12"),
                title: None,
                doc: None,
                slug: None,
                domain: None,
                state: None,
                section: None,
            },
        )
        .unwrap();
        let tpl = sidecar::template_for(&Schema::load(cwd).unwrap(), "plan");
        assert_eq!(tpl.total_lines, 30);
        assert_eq!(tpl.sections.len(), 1);
        let body =
            std::fs::read_to_string(cwd.join(PLANNING_DIR).join("tasks/12/plan.md")).unwrap();
        assert!(body.contains("总预算 30 行"), "{body}");
        assert!(sidecar::validate(&body, &tpl).is_empty());
        // Past the custom 30-line budget the overrun fires: the skeleton
        // heading is 1 counted line, 30 filler lines make 31 > 30. The
        // built-in 60 would not have caught this.
        let mut over = body;
        for i in 0..30 {
            over.push_str(&format!("filler{i}\n"));
        }
        let v = sidecar::validate(&over, &tpl);
        assert!(v.iter().any(|x| x.msg.contains("总行数超预算")), "{v:?}");
    }
}
