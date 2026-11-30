//! `w1mer doctor`: read-only archive/install health check.
//!
//! Errors are structural (corrupt schema/STATE, duplicate or broken rows);
//! warnings are drift (legacy docs, stale agent copies, zombie ledger entries).

use anyhow::Result;
use std::collections::BTreeMap;
use std::path::Path;

use crate::assets;
use crate::frontmatter;
use crate::schema::Schema;
use crate::util::PLANNING_DIR;

struct Report {
    errors: Vec<String>,
    warns: Vec<String>,
}

impl Report {
    fn error(&mut self, msg: impl Into<String>) {
        self.errors.push(msg.into());
    }
    fn warn(&mut self, msg: impl Into<String>) {
        self.warns.push(msg.into());
    }
}

fn doc_status(cwd: &Path, cell: &str) -> (&'static str, String) {
    let d = cell.trim();
    if d.is_empty() || d == "—" || d == "-" {
        return ("none", d.to_string());
    }
    let token = d.split_whitespace().next().unwrap_or(d);
    let candidates = [
        cwd.join(token),
        cwd.join(PLANNING_DIR).join(token),
        cwd.join(PLANNING_DIR).join("detail").join(token),
        cwd.join(PLANNING_DIR)
            .join("detail")
            .join("explore")
            .join(token),
    ];
    if candidates.iter().any(|p| p.exists()) {
        return ("ok", d.to_string());
    }
    if token.contains('/') {
        ("missing", d.to_string())
    } else {
        ("label", d.to_string())
    }
}

pub fn run(cwd: &Path, schema: &Schema, json: bool, verbose: bool) -> Result<i32> {
    let mut report = Report {
        errors: Vec::new(),
        warns: Vec::new(),
    };
    let root = cwd.join(PLANNING_DIR);

    // 1. Per-type directories: unindexed / duplicate / unresolved ids.
    for (name, tdef) in &schema.types {
        if name == "task" {
            if !root.join("ROADMAP.md").exists() {
                report.error("task: .w1mer/ROADMAP.md missing");
            }
            continue;
        }
        let dir = root.join(&tdef.dir);
        if !dir.is_dir() {
            report.warn(format!(
                "{name}: directory {}/ missing (no entries yet)",
                tdef.dir
            ));
            continue;
        }
        // Read every candidate file, not the id map: the map silently collapses
        // duplicates, and duplicate ids are exactly what doctor must report.
        let mut files = Vec::new();
        collect_md(&dir, tdef.recursive, &mut files)?;
        files.sort();
        let mut ids: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let mut no_id: Vec<String> = Vec::new();
        for p in &files {
            let fname = p
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("")
                .to_string();
            let meta = frontmatter::read_meta(p)?;
            match frontmatter::get(&meta, "id") {
                Some(id) => {
                    if id.contains('{') {
                        report.warn(format!(
                            "{name}: unresolved id template {id:?} in {fname} \
                             (adopt it: w1mer adopt {name} {})",
                            p.strip_prefix(cwd).unwrap_or(p).display()
                        ));
                    }
                    ids.entry(id.to_string()).or_default().push(fname);
                }
                None => no_id.push(fname),
            }
        }
        for (id, names) in &ids {
            if names.len() > 1 {
                report.warn(format!(
                    "{name}: duplicate id {id} ({}); only one can be indexed",
                    names.join(" vs ")
                ));
            }
        }
        if !no_id.is_empty() {
            let shown: Vec<String> = no_id.iter().take(3).cloned().collect();
            let more = if no_id.len() > 3 {
                format!(", ... (+{})", no_id.len() - 3)
            } else {
                String::new()
            };
            report.warn(format!(
                "{name}: {} file(s) without frontmatter id are not indexed: {}{}",
                no_id.len(),
                shown.join(", "),
                more
            ));
        }
        // Subdirectories with unindexed docs (legacy `explore/` trees).
        let mut subdirs: Vec<_> = std::fs::read_dir(&dir)?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.is_dir())
            .collect();
        subdirs.sort();
        for sd in subdirs {
            let n = walk_count(&sd);
            if n > 0 && !tdef.recursive {
                let rel = sd.strip_prefix(cwd).unwrap_or(&sd).display().to_string();
                report.warn(format!(
                    "{name}: {rel} holds {n} unindexed file(s); run \
                     'w1mer adopt {name} {rel} --all --dry-run' (referenced files need \
                     --include-referenced, or add ids and set `recursive: true`)"
                ));
            }
        }
    }

    // 2. ROADMAP structural checks.
    let road = root.join("ROADMAP.md");
    if road.exists() {
        let text = std::fs::read_to_string(&road)?;
        let rows = crate::roadmap::all_rows(&text);
        let task = schema.types.get("task");
        let open_states = task.map(|t| t.open_states.as_slice()).unwrap_or(&[]);
        let legal_status = |state: &str| match task {
            Some(t) if !t.states.is_empty() => t.states.iter().any(|s| s == state),
            _ => matches!(state, "todo" | "done" | "reviewed" | "issue"),
        };
        let mut counts: BTreeMap<String, usize> = BTreeMap::new();
        for r in &rows {
            *counts.entry(r.id.clone()).or_default() += 1;
            if r.raw_len > 5 {
                report.error(format!(
                    "{id} has {} columns (unescaped `|` in a cell)",
                    r.raw_len + 1,
                    id = r.id
                ));
            }
            if !legal_status(r.status()) {
                report.error(format!("{} has illegal status {:?}", r.id, r.status()));
            }
        }
        for (id, n) in counts.iter().filter(|(_, n)| **n > 1) {
            report.error(format!("duplicate task id {id} appears {n} times"));
        }
        // Parent/child contradictions.
        let by_id: BTreeMap<&str, &crate::roadmap::TaskRow> =
            rows.iter().map(|r| (r.id.as_str(), r)).collect();
        let mut parents_all_closed = Vec::new();
        for row in &rows {
            if !row.is_open_in(open_states) {
                continue;
            }
            let prefix = format!("{}.", row.id);
            let kids: Vec<&&crate::roadmap::TaskRow> = by_id
                .iter()
                .filter(|(id, _)| id.starts_with(&prefix))
                .map(|(_, r)| r)
                .collect();
            if !kids.is_empty() && kids.iter().all(|k| !k.is_open_in(open_states)) {
                parents_all_closed.push(row.id.clone());
            }
        }
        // The other direction: a closed parent must not have open descendants.
        let mut closed_with_open_kids = Vec::new();
        for row in &rows {
            if row.is_open_in(open_states) {
                continue;
            }
            let prefix = format!("{}.", row.id);
            if by_id
                .iter()
                .any(|(id, kid)| id.starts_with(&prefix) && kid.is_open_in(open_states))
            {
                closed_with_open_kids.push(row.id.clone());
            }
        }
        let mut missing_docs = Vec::new();
        let mut label_docs = Vec::new();
        let mut no_card = Vec::new();
        for row in &rows {
            if row.is_open_in(open_states) {
                let (kind, d) = doc_status(cwd, row.doc());
                match kind {
                    "missing" => missing_docs.push((row.id.clone(), d)),
                    "label" => label_docs.push((row.id.clone(), d)),
                    "none" => no_card.push(row.id.clone()),
                    _ => {}
                }
            }
        }
        let open = rows.iter().filter(|r| r.is_open_in(open_states)).count();
        report.warn(format!(
            "roadmap: {} rows, {open} open, {} closed",
            rows.len(),
            rows.len() - open
        ));

        // Review doc state must agree with the task row it belongs to.
        let mut review_mismatches = Vec::new();
        for row in &rows {
            let rel = format!("review/R_{}.md", row.id.replace('.', "_"));
            let path = root.join(&rel);
            let Some(state) = frontmatter::read_meta(&path)
                .ok()
                .and_then(|meta| frontmatter::get(&meta, "state").map(str::to_string))
            else {
                if row.status() == "reviewed" {
                    review_mismatches.push(format!("{}: reviewed but {rel} is missing", row.id));
                }
                continue;
            };
            let mismatch = match (row.status(), state.as_str()) {
                ("reviewed", s) if s != "ok" => Some(format!("reviewed but review state is {s}")),
                ("issue", s) if s != "issues" => Some(format!("issue but review state is {s}")),
                (s, "issues") if s != "issue" => {
                    Some(format!("review state is issues but task is {s}"))
                }
                ("issue", "ok") => Some("review is ok but task is issue".to_string()),
                _ => None,
            };
            if let Some(msg) = mismatch {
                review_mismatches.push(format!("{}: {msg}", row.id));
            }
        }
        if !review_mismatches.is_empty() {
            if verbose {
                for m in &review_mismatches {
                    report.warn(format!("review/task mismatch — {m}"));
                }
            } else {
                report.warn(format!(
                    "{} task/review state mismatch(es) (--verbose lists them)",
                    review_mismatches.len()
                ));
            }
        }
        if verbose {
            for id in &parents_all_closed {
                report.warn(format!(
                    "parent {id} is open but all descendants are closed"
                ));
            }
            for id in &closed_with_open_kids {
                report.warn(format!("parent {id} is closed but has open descendants"));
            }
            for (id, d) in &missing_docs {
                report.warn(format!("{id} Doc points at a missing file {d}"));
            }
            for (id, d) in &label_docs {
                report.warn(format!("{id} Doc is a label, not a path: {d:?}"));
            }
            for id in &no_card {
                report.warn(format!("{id} has no detail card (Doc is empty)"));
            }
        } else {
            if !parents_all_closed.is_empty() {
                report.warn(format!(
                    "{} parent task(s) are open while all descendants are closed (--verbose lists them)",
                    parents_all_closed.len()
                ));
            }
            if !closed_with_open_kids.is_empty() {
                report.warn(format!(
                    "{} parent task(s) are closed while descendants are open (--verbose lists them)",
                    closed_with_open_kids.len()
                ));
            }
            if !missing_docs.is_empty() || !label_docs.is_empty() || !no_card.is_empty() {
                report.warn(format!(
                    "{} open task(s) have no usable detail card ({} missing path, {} label, {} empty); \
                     this is the readiness backlog (--verbose lists them)",
                    missing_docs.len() + label_docs.len() + no_card.len(),
                    missing_docs.len(),
                    label_docs.len(),
                    no_card.len()
                ));
            }
        }
    }

    // 3. STATE ledger.
    let sp = state_path(cwd);
    if sp.exists() {
        match crate::state::load(cwd) {
            Err(e) => report.error(format!("STATE.json unreadable: {e}")),
            Ok(st) => {
                if let Some(cur) = &st.current {
                    match st.tasks.get(cur) {
                        None => report.error(format!("STATE.json: current={cur} has no record")),
                        Some(entry) => {
                            if entry.end.is_none() && !entry.missing_roles().is_empty() {
                                report.warn(format!(
                                    "current batch {cur} is missing roles: {}",
                                    entry.missing_roles().join(", ")
                                ));
                            }
                            if entry.delivered_by.as_deref() == Some("incomplete") {
                                report.warn(format!(
                                    "task {cur} was closed incomplete: {}",
                                    entry.missing_roles.clone().unwrap_or_default().join(", ")
                                ));
                            }
                        }
                    }
                }
                let zombies: Vec<String> = st
                    .tasks
                    .iter()
                    .filter(|(id, e)| e.end.is_none() && Some(id.as_str()) != st.current.as_deref())
                    .map(|(id, _)| id.clone())
                    .collect();
                if !zombies.is_empty() {
                    report.warn(format!(
                        "STATE.json has {} unclosed non-current entr{}: {}",
                        zombies.len(),
                        if zombies.len() == 1 { "y" } else { "ies" },
                        zombies.join(", ")
                    ));
                }
                if verbose && st.tasks.len() > 200 {
                    report.warn(format!(
                        "STATE.json holds {} task records; consider `w1mer archive`",
                        st.tasks.len()
                    ));
                }
            }
        }
    }

    // 3b. The skill and the binary are distributed separately: refuse to
    // pretend a stale binary is fine.
    if let Some(min) = &schema.min_cli {
        let current = env!("CARGO_PKG_VERSION");
        if !crate::util::version_ge(current, min) {
            report.error(format!(
                "w1mer {current} is older than this archive's min_cli {min}; upgrade the binary"
            ));
        }
    }

    // 3c. The agents invoke `w1mer` from PATH; a stale launcher shadowing the
    // binary is a classic migration failure.
    let exe = std::env::current_exe().ok();
    match which("w1mer") {
        None => report.warn("w1mer is not on PATH; agents will not find the CLI"),
        Some(found) => {
            let same = match (&exe, found.canonicalize()) {
                (Some(a), Ok(b)) => a.canonicalize().map(|a| a == b).unwrap_or(false),
                _ => false,
            };
            if !same {
                report.warn(format!(
                    "`w1mer` on PATH resolves to {} (not this binary: {}); \
                     re-run `w1mer install` or fix PATH order",
                    found.display(),
                    exe.map(|p| p.display().to_string())
                        .unwrap_or_else(|| "-".into())
                ));
            }
        }
    }

    // 4. Dual-schema drift: a root `w1mer.yaml` next to `.w1mer/schema.yaml`.
    if cwd.join("w1mer.yaml").exists() {
        report.warn(
            "root w1mer.yaml exists alongside .w1mer/schema.yaml; the CLI only reads the latter",
        );
    }

    // 5. Installed host agents vs the copies embedded in this binary.
    let mut drift: BTreeMap<String, (usize, usize)> = BTreeMap::new();
    for (host, rel, bytes) in assets::HOST_AGENTS {
        let Some(dest) = host_dir(host) else { continue };
        if !dest.is_dir() {
            continue;
        }
        let installed = dest.join(rel);
        let entry = drift.entry(host.to_string()).or_default();
        if !installed.exists() {
            entry.0 += 1;
            if verbose {
                report.warn(format!(
                    "{host}: agent {rel} not installed in {}",
                    dest.display()
                ));
            }
        } else if std::fs::read(&installed)
            .map(|b| b != *bytes)
            .unwrap_or(true)
        {
            entry.1 += 1;
            if verbose {
                report.warn(format!(
                    "{host}: agent {rel} differs from the embedded copy (re-run 'w1mer install --host {host}')"
                ));
            }
        }
    }
    for (host, (missing, differs)) in drift {
        if missing + differs > 0 {
            report.warn(format!(
                "{host}: {missing} agent file(s) missing, {differs} differ from the embedded copy \
                 (re-run 'w1mer install --host {host}')"
            ));
        }
    }

    // 6. Orientation map budget: it is a fast path, not a second overview doc.
    let mut maps = Vec::new();
    for name in ["ARCH_MAP.md", "ORIENT.md"] {
        let path = root.join("codebase").join(name);
        if let Ok(text) = std::fs::read_to_string(&path) {
            let lines = text.lines().count();
            maps.push((name, lines));
            if lines > 120 {
                report.warn(format!(
                    "codebase/{name} is {lines} lines (budget 120); trim it or move detail into module docs"
                ));
            }
        }
    }
    if maps.len() > 1 {
        report.warn(
            "both codebase/ARCH_MAP.md and codebase/ORIENT.md exist; agents read only the first one",
        );
    }

    // 7. CHANGES.md backlog: too many un-compacted lines means sync never ran.
    let changes = root.join("detail").join("CHANGES.md");
    if let Ok(text) = std::fs::read_to_string(&changes) {
        let deltas = crate::cmd::codebase::parse_deltas(&text);
        let lines = text.lines().count();
        if deltas.len() > 50 {
            report.warn(format!(
                "detail/CHANGES.md has {} un-compacted delta(s); run `w1mer sync --apply`",
                deltas.len()
            ));
        } else if lines > 300 {
            report.warn(format!(
                "detail/CHANGES.md is {lines} lines but holds only {} delta bullet(s); \
                 only `## Deltas` bullets are compacted, so prose there is dead weight \
                 (move it to review/ or results/)",
                deltas.len()
            ));
        }
    }

    if json {
        let payload = serde_json::json!({
            "errors": report.errors,
            "warnings": report.warns,
        });
        println!("{}", serde_json::to_string_pretty(&payload)?);
    } else {
        for w in &report.warns {
            println!("WARN  {w}");
        }
        for e in &report.errors {
            println!("ERROR {e}");
        }
        println!(
            "doctor: {} error(s), {} warning(s)  (w1mer {})",
            report.errors.len(),
            report.warns.len(),
            env!("CARGO_PKG_VERSION")
        );
    }
    Ok(if report.errors.is_empty() { 0 } else { 1 })
}

fn which(name: &str) -> Option<std::path::PathBuf> {
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        let cand = dir.join(if cfg!(windows) {
            format!("{name}.exe")
        } else {
            name.to_string()
        });
        if cand.is_file() {
            return Some(cand);
        }
    }
    None
}

fn state_path(cwd: &Path) -> std::path::PathBuf {
    cwd.join(PLANNING_DIR).join(crate::state::STATE_NAME)
}

fn collect_md(dir: &Path, recursive: bool, out: &mut Vec<std::path::PathBuf>) -> Result<()> {
    let mut entries: Vec<_> = std::fs::read_dir(dir)?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .collect();
    entries.sort();
    for p in entries {
        if p.is_dir() {
            if recursive {
                collect_md(&p, recursive, out)?;
            }
            continue;
        }
        let fname = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if fname == "INDEX.md" || fname == "CHANGES.md" || fname.starts_with('.') {
            continue;
        }
        if p.extension().and_then(|e| e.to_str()) == Some("md") {
            out.push(p);
        }
    }
    Ok(())
}

fn walk_count(dir: &Path) -> usize {
    let mut n = 0;
    if let Ok(entries) = std::fs::read_dir(dir) {
        for e in entries.flatten() {
            let p = e.path();
            if p.is_dir() {
                n += walk_count(&p);
            } else if p.extension().and_then(|x| x.to_str()) == Some("md") {
                n += 1;
            }
        }
    }
    n
}

pub fn host_dir(host: &str) -> Option<std::path::PathBuf> {
    let home = crate::util::home_dir()?;
    Some(match host {
        "opencode" => home.join(".config/opencode/agents"),
        "claude-code" => home.join(".claude/agents"),
        "codex" => home.join(".codex/agents"),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn doc_status_kinds() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp.path().join(".w1mer/detail")).unwrap();
        std::fs::write(tmp.path().join(".w1mer/detail/card.md"), "x").unwrap();
        assert_eq!(doc_status(tmp.path(), "—").0, "none");
        assert_eq!(doc_status(tmp.path(), "card.md").0, "ok");
        assert_eq!(doc_status(tmp.path(), "detail/card.md").0, "ok");
        assert_eq!(doc_status(tmp.path(), "split/missing.md").0, "missing");
        assert_eq!(doc_status(tmp.path(), "some label").0, "label");
    }
}
