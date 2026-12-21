//! Series primitives shared by `new`, `adopt`, `set`, `build` and `list`.
//!
//! Content files are the source of truth; ids come from the schema registry.

use anyhow::{anyhow, bail, Result};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::frontmatter;
use crate::schema::{Schema, TypeDef};
use crate::util::PLANNING_DIR;

pub(crate) fn walk(dir: &Path, recursive: bool, out: &mut Vec<PathBuf>) -> Result<()> {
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

/// Candidate paths a ROADMAP `Doc` token may point at: repo-relative,
/// `.w1mer/`-relative, the `detail/` defaults, and every non-task type
/// directory. First existing candidate wins.
pub fn doc_token_candidates(cwd: &Path, schema: &Schema, token: &str) -> Vec<PathBuf> {
    let planning = cwd.join(PLANNING_DIR);
    let mut out = vec![
        cwd.join(token),
        planning.join(token),
        planning.join("detail").join(token),
        planning.join("detail").join("explore").join(token),
    ];
    // Custom types own their own directories; a Doc cell may reference a file
    // by name (e.g. an RFC in `rfc/`), so check every non-task type dir too.
    for (name, tdef) in &schema.types {
        if name != "task" {
            out.push(planning.join(&tdef.dir).join(token));
        }
    }
    out
}

/// Classify a ROADMAP `Doc` cell: `ok`, `missing`, `label` or `none`.
pub fn doc_cell_status(cwd: &Path, schema: &Schema, cell: &str) -> (&'static str, String) {
    let d = cell.trim();
    if d.is_empty() || d == "—" || d == "-" {
        return ("none", d.to_string());
    }
    let token = d.split_whitespace().next().unwrap_or(d);
    if doc_token_candidates(cwd, schema, token)
        .iter()
        .any(|p| p.exists())
    {
        return ("ok", d.to_string());
    }
    if token.contains('/') {
        ("missing", d.to_string())
    } else {
        ("label", d.to_string())
    }
}

/// Whether a `Doc` cell resolves to a real file.
pub fn doc_cell_exists(cwd: &Path, schema: &Schema, cell: &str) -> bool {
    doc_cell_status(cwd, schema, cell).0 == "ok"
}

/// Normalize a review verdict word to the task-side review states.
///
/// `pass` and `ok` mean `ok`; `issue`, `issues` and `fail` mean `issues`.
/// Case is ignored and surrounding punctuation / markdown emphasis is
/// trimmed. Any other text has no verdict.
pub fn normalize_review_verdict(raw: &str) -> Option<&'static str> {
    let word = raw.trim().trim_matches(|c: char| !c.is_alphanumeric());
    match word.to_ascii_lowercase().as_str() {
        "pass" | "ok" => Some("ok"),
        "issue" | "issues" | "fail" => Some("issues"),
        _ => None,
    }
}

/// Read the verdict from a review body's `## 判定` section.
///
/// The first non-empty, non-comment line after the heading is the verdict;
/// an unfilled skeleton comment or a missing section yields `None`.
pub fn review_verdict_from_body(text: &str) -> Option<&'static str> {
    let normalized = text.replace("\r\n", "\n");
    let (_, body) = frontmatter::parse(&normalized);
    let mut in_section = false;
    let mut in_comment = false;
    for line in body.lines() {
        let trimmed = line.trim();
        if in_comment {
            if trimmed.contains("-->") {
                in_comment = false;
            }
            continue;
        }
        if !in_section {
            if trimmed
                .strip_prefix("## ")
                .map(str::trim)
                .is_some_and(|h| h == "判定")
            {
                in_section = true;
            }
            continue;
        }
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.starts_with("<!--") {
            if !trimmed.contains("-->") {
                in_comment = true;
            }
            continue;
        }
        if trimmed.starts_with('#') {
            return None;
        }
        return normalize_review_verdict(trimmed);
    }
    None
}

/// Resolve the review state of a document.
///
/// Frontmatter `state` wins when present (legacy migrated reviews use
/// `ok`/`issues`). Task-side review docs written from the current template
/// carry no frontmatter, so their state comes from the `## 判定` verdict.
pub fn review_state_for(path: &Path, rel: &str) -> Option<String> {
    if let Ok(meta) = frontmatter::read_meta(path) {
        if let Some(state) = frontmatter::get(&meta, "state") {
            return Some(state.to_string());
        }
    }
    if rel.starts_with("tasks/") && path.is_file() {
        if let Ok(text) = std::fs::read_to_string(path) {
            if let Some(state) = review_verdict_from_body(&text) {
                return Some(state.to_string());
            }
        }
    }
    None
}

/// Relative path (under `.w1mer/`) of a task's review doc, plus existence.
///
/// The task-side slot (`tasks/<task>/review.md`) wins when it exists — the
/// series retirement moved the reviews there. Without one, the review type
/// owns its directory, id and filename pattern; failing that, the built-in
/// `review/R_{roadmap}.md` layout is used.
pub fn review_doc_for(cwd: &Path, schema: &Schema, task_id: &str) -> (String, bool) {
    let side_rel = format!("tasks/{}/review.md", task_id.replace('.', "/"));
    if cwd.join(PLANNING_DIR).join(&side_rel).exists() {
        return (side_rel, true);
    }
    let (dir, file) = match schema.types.get("review") {
        Some(tdef) => {
            let roadmap = task_id.replace('.', "_");
            let id = if tdef.id.contains("{roadmap}") {
                tdef.id.replace("{roadmap}", &roadmap)
            } else {
                next_id(tdef, Some(task_id), None, &[])
            };
            let file = tdef
                .file_pattern()
                .replace("{id}", &id)
                .replace("{slug}", &roadmap);
            (tdef.dir.clone(), file)
        }
        None => {
            let file = format!("R_{}.md", task_id.replace('.', "_"));
            ("review".to_string(), file)
        }
    };
    let rel = format!("{dir}/{file}");
    let exists = cwd.join(PLANNING_DIR).join(&rel).exists();
    (rel, exists)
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

/// Whether an entry's frontmatter marks it closed (the INDEX bottom section).
///
/// The `state` field is the only basis: an entry without frontmatter (or
/// without a state) stays open. A schema-declared `closed_states` set wins;
/// the built-in fallback is the W1MER task protocol plus fixed bugs.
pub fn entry_is_closed(tdef: &TypeDef, meta: &frontmatter::Meta) -> bool {
    let Some(state) = frontmatter::get(meta, "state") else {
        return false;
    };
    if !tdef.closed_states.is_empty() {
        return tdef.closed_states.iter().any(|s| s == state);
    }
    matches!(state, "done" | "reviewed" | "fixed")
}

pub fn preorder_sort(ids: Vec<String>, domains: &[String]) -> Vec<String> {
    // Mirrors the Python key `(prefix, numbers, id)`. A `<prefix>_<domain>_<n>`
    // id whose middle token is a declared domain ranks first in that domain's
    // semantic order, so `PERF_gc_01`, `PLAN_gc_07`, etc. all sort by the
    // `domains:` list rather than alphabetically. Everything else keeps the
    // numeric pre-order (so `R_B048` still sorts after every `R_<digits>` id).
    static NUM_RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static DOMAIN_RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let num_re = NUM_RE.get_or_init(|| regex::Regex::new(r"\d+").unwrap());
    let domain_re = DOMAIN_RE.get_or_init(|| regex::Regex::new(r"^[^_]+_(\w+)_(\d+)$").unwrap());

    let mut keyed: Vec<(u8, usize, String, Vec<u64>, String)> = ids
        .into_iter()
        .map(|id| {
            if !domains.is_empty() {
                if let Some(c) = domain_re.captures(&id) {
                    let dom = &c[1];
                    if let Some(idx) = domains.iter().position(|d| d == dom) {
                        let seq: u64 = c[2].parse().unwrap_or(0);
                        return (0, idx, String::new(), vec![seq], id.clone());
                    }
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
pub(crate) fn body_for(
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

pub(crate) fn valid_state(tdef: &TypeDef, state: &str) -> Result<()> {
    if !tdef.states.is_empty() && !tdef.states.iter().any(|s| s == state) {
        bail!("state '{state}' not in [{}]", tdef.states.join(", "));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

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

    #[test]
    fn domain_order_applies_to_any_prefix() {
        let ids = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let domains = vec!["gc".to_string(), "api".to_string()];

        // PERF keeps its existing semantic ordering.
        assert_eq!(
            preorder_sort(ids(&["PERF_gc_02", "PERF_api_01"]), &domains),
            ids(&["PERF_gc_02", "PERF_api_01"])
        );
        // Any `<prefix>_<domain>_<n>` type gets the same treatment.
        assert_eq!(
            preorder_sort(ids(&["PLAN_api_07", "PLAN_gc_03"]), &domains),
            ids(&["PLAN_gc_03", "PLAN_api_07"])
        );
        // A middle token that is not a declared domain falls back to numeric
        // pre-order and sorts after the ranked domains.
        assert_eq!(
            preorder_sort(ids(&["PLAN_zzz_01", "PLAN_api_02", "PLAN_gc_01"]), &domains),
            ids(&["PLAN_gc_01", "PLAN_api_02", "PLAN_zzz_01"])
        );
    }

    #[test]
    fn entry_is_closed_uses_frontmatter_state() {
        let tdef = TypeDef::default();
        let mut meta = vec![("state".to_string(), "fixed".to_string())];
        assert!(entry_is_closed(&tdef, &meta));
        meta[0].1 = "active".to_string();
        assert!(!entry_is_closed(&tdef, &meta));
        // No frontmatter (or no state) stays open.
        assert!(!entry_is_closed(&tdef, &frontmatter::Meta::new()));

        // A declared closed_states set wins over the built-in fallback.
        let custom = TypeDef {
            closed_states: vec!["ok".to_string()],
            ..Default::default()
        };
        meta[0].1 = "ok".to_string();
        assert!(entry_is_closed(&custom, &meta));
        meta[0].1 = "fixed".to_string();
        assert!(!entry_is_closed(&custom, &meta));
    }

    #[test]
    fn doc_cell_status_kinds() {
        let tmp = tempfile::tempdir().unwrap();
        let schema = Schema::default();
        std::fs::create_dir_all(tmp.path().join(".w1mer/detail")).unwrap();
        std::fs::write(tmp.path().join(".w1mer/detail/card.md"), "x").unwrap();
        assert_eq!(doc_cell_status(tmp.path(), &schema, "—").0, "none");
        assert_eq!(doc_cell_status(tmp.path(), &schema, "card.md").0, "ok");
        assert_eq!(
            doc_cell_status(tmp.path(), &schema, "detail/card.md").0,
            "ok"
        );
        assert_eq!(
            doc_cell_status(tmp.path(), &schema, "split/missing.md").0,
            "missing"
        );
        assert_eq!(
            doc_cell_status(tmp.path(), &schema, "some label").0,
            "label"
        );
        assert!(doc_cell_exists(tmp.path(), &schema, "card.md"));
        assert!(!doc_cell_exists(tmp.path(), &schema, "—"));
    }

    #[test]
    fn doc_cell_status_uses_custom_schema_dirs() {
        let tmp = tempfile::tempdir().unwrap();
        let schema = Schema {
            types: BTreeMap::from([
                (
                    "task".to_string(),
                    TypeDef {
                        dir: "detail".into(),
                        ..Default::default()
                    },
                ),
                (
                    "rfc".to_string(),
                    TypeDef {
                        dir: "rfc".into(),
                        ..Default::default()
                    },
                ),
                (
                    "plan".to_string(),
                    TypeDef {
                        dir: "plans".into(),
                        ..Default::default()
                    },
                ),
            ]),
            ..Default::default()
        };
        std::fs::create_dir_all(tmp.path().join(".w1mer/rfc")).unwrap();
        std::fs::write(tmp.path().join(".w1mer/rfc/RFC_01_design.md"), "x").unwrap();
        std::fs::create_dir_all(tmp.path().join(".w1mer/plans")).unwrap();
        std::fs::write(tmp.path().join(".w1mer/plans/plan.md"), "x").unwrap();
        assert_eq!(
            doc_cell_status(tmp.path(), &schema, "RFC_01_design.md").0,
            "ok"
        );
        assert_eq!(doc_cell_status(tmp.path(), &schema, "plan.md").0, "ok");
        assert!(doc_cell_exists(tmp.path(), &schema, "RFC_01_design.md"));
    }

    #[test]
    fn review_verdict_reads_the_first_non_comment_line_under_the_heading() {
        assert_eq!(
            review_verdict_from_body(
                "<!-- skeleton -->\n\n## 判定\n\n<!-- pass | issue -->\n`Pass`\n"
            ),
            Some("ok")
        );
        assert_eq!(
            review_verdict_from_body("## 判定\n\n**ISSUE**。\n\n## 问题清单\n无\n"),
            Some("issues")
        );
        assert_eq!(
            review_verdict_from_body("---\nid: R_01\nstate: ok\n---\n## 判定\nfail\n"),
            Some("issues")
        );
        // Unfilled template comments and later sections do not supply a verdict.
        assert_eq!(
            review_verdict_from_body(
                "## 判定\n<!-- 一词：pass | issue | fail -->\n## 证据\npass\n"
            ),
            None
        );
        assert_eq!(review_verdict_from_body("## 判定\nmaybe\n"), None);
        assert_eq!(review_verdict_from_body("# Review\n"), None);
    }

    #[test]
    fn review_state_prefers_frontmatter_and_falls_back_for_task_side_docs() {
        let tmp = tempfile::tempdir().unwrap();
        let legacy = tmp.path().join("R_01.md");
        std::fs::write(&legacy, "---\nstate: issues\n---\n## 判定\npass\n").unwrap();
        assert_eq!(
            review_state_for(&legacy, "review/R_01.md").as_deref(),
            Some("issues")
        );
        let sidecar = tmp.path().join("review.md");
        std::fs::write(&sidecar, "## 判定\npass\n").unwrap();
        assert_eq!(
            review_state_for(&sidecar, "tasks/01/review.md").as_deref(),
            Some("ok")
        );
        // Legacy non-task-side docs without frontmatter state stay unresolved.
        assert_eq!(review_state_for(&sidecar, "review/R_01.md"), None);
        // Existing sidecars without a verdict also stay unresolved.
        std::fs::write(&sidecar, "## 判定\n<!-- 一词：pass | issue | fail -->\n").unwrap();
        assert_eq!(review_state_for(&sidecar, "tasks/01/review.md"), None);
        assert_eq!(
            review_state_for(&tmp.path().join("missing.md"), "tasks/01/review.md"),
            None
        );
    }

    #[test]
    fn review_doc_uses_the_schema_type_or_falls_back() {
        let tmp = tempfile::tempdir().unwrap();
        let fallback = Schema::default();
        assert_eq!(
            review_doc_for(tmp.path(), &fallback, "05.1"),
            ("review/R_05_1.md".to_string(), false)
        );

        let schema = Schema {
            types: BTreeMap::from([(
                "review".to_string(),
                TypeDef {
                    dir: "audit".into(),
                    id: "A_{roadmap}".into(),
                    file: Some("{id}_{slug}.md".into()),
                    ..Default::default()
                },
            )]),
            ..Default::default()
        };
        assert_eq!(
            review_doc_for(tmp.path(), &schema, "05.1"),
            ("audit/A_05_1_05_1.md".to_string(), false)
        );
        std::fs::create_dir_all(tmp.path().join(".w1mer/audit")).unwrap();
        std::fs::write(tmp.path().join(".w1mer/audit/A_05_1_05_1.md"), "x").unwrap();
        assert_eq!(
            review_doc_for(tmp.path(), &schema, "05.1"),
            ("audit/A_05_1_05_1.md".to_string(), true)
        );
    }
}
