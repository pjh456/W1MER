//! `w1mer lint`: template conformance of the task-side documents.
//!
//! The scan walks the live `tasks/` tree. A slot file (`plan.md`,
//! `review-2.md`, ...) is validated against its role template; every other
//! `.md` in a task directory is an untemplated legacy document. Legacy docs
//! are reported, never rejected: the migration moved them in as they were.
//! `doctor` aggregates the counts as one warning.

use std::path::Path;

use crate::cmd::sidecar;
use crate::schema::Schema;
use crate::tasks;
use crate::util::PLANNING_DIR;

/// One template violation: the `.w1mer/`-relative path plus the violation.
pub type Violation = (String, sidecar::Violation);

pub struct LintReport {
    /// Slot files failing their role template.
    pub violations: Vec<Violation>,
    /// `.md` files in task directories that carry no template (legacy).
    pub legacy: Vec<String>,
    /// Slot files scanned.
    pub scanned: usize,
}

/// The lint scan: every slot file in `tasks/` against its role template,
/// every other `.md` in a task directory counted as legacy.
pub fn scan(cwd: &Path, schema: &Schema) -> LintReport {
    let root = cwd.join(PLANNING_DIR);
    let mut report = LintReport {
        violations: Vec::new(),
        legacy: Vec::new(),
        scanned: 0,
    };
    let Ok(files) = tasks::walk_files(&root.join(tasks::TASKS_DIR)) else {
        return report;
    };
    for f in files {
        let Some(dir) = f.path.parent() else { continue };
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        let mut names: Vec<std::path::PathBuf> = entries.flatten().map(|e| e.path()).collect();
        names.sort();
        for path in names {
            if !path.is_file() {
                continue;
            }
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            let rel = path
                .strip_prefix(&root)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            match sidecar::role_of_file(name) {
                Some(role) => {
                    report.scanned += 1;
                    let tpl = sidecar::template_for(schema, role);
                    let Ok(text) = std::fs::read_to_string(&path) else {
                        report.violations.push((
                            rel,
                            sidecar::Violation {
                                line: 0,
                                msg: "文件不可读".to_string(),
                            },
                        ));
                        continue;
                    };
                    for v in sidecar::validate(&text, &tpl) {
                        report.violations.push((rel.clone(), v));
                    }
                }
                None if name.ends_with(".md") => {
                    report.legacy.push(rel);
                }
                None => {}
            }
        }
    }
    report
}

pub fn run(cwd: &Path, schema: &Schema, json: bool) -> Result<(), anyhow::Error> {
    let report = scan(cwd, schema);
    if json {
        let payload = serde_json::json!({
            "scanned": report.scanned,
            "violations": report.violations.iter().map(|(rel, v)| serde_json::json!({
                "path": rel, "line": v.line, "msg": v.msg,
            })).collect::<Vec<_>>(),
            "legacy": report.legacy,
        });
        println!("{}", serde_json::to_string_pretty(&payload)?);
        return Ok(());
    }
    for (rel, v) in &report.violations {
        println!("{PLANNING_DIR}/{rel}: {v}");
    }
    for rel in &report.legacy {
        println!("{PLANNING_DIR}/{rel}: 无模板旧格式文档");
    }
    println!(
        "lint: {} slot file(s) scanned, {} violation(s), {} legacy doc(s) \
         (存量宽容，只报不拒)",
        report.scanned,
        report.violations.len(),
        report.legacy.len()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cmd::new::NewArgs;
    use crate::schema::Schema;

    fn scaffold() -> tempfile::TempDir {
        let tmp = tempfile::tempdir().unwrap();
        crate::cmd::init::run(tmp.path()).unwrap();
        tmp
    }

    #[test]
    fn lint_reports_violations_and_legacy_docs_without_failing() {
        let tmp = scaffold();
        let cwd = tmp.path();
        let schema = Schema::load(cwd).unwrap();
        crate::cmd::roadmap_cmds::run_set_task(
            cwd,
            &schema,
            &crate::cmd::roadmap_cmds::SetTaskArgs {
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
        crate::cmd::new::run_new(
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
        // A fresh skeleton scans clean.
        let report = scan(cwd, &Schema::load(cwd).unwrap());
        assert_eq!(report.scanned, 1);
        assert!(report.violations.is_empty());
        assert!(report.legacy.is_empty());

        // Break it: drop a section and drop a legacy doc into the task dir.
        let plan = cwd.join(".w1mer/tasks/12/plan.md");
        let text = std::fs::read_to_string(&plan).unwrap();
        std::fs::write(&plan, text.replace("## 方案", "## 办法")).unwrap();
        std::fs::write(cwd.join(".w1mer/tasks/12/old_note.md"), "# 旧文档\n").unwrap();

        let report = scan(cwd, &Schema::load(cwd).unwrap());
        assert!(report
            .violations
            .iter()
            .any(|(_, v)| v.msg.contains("缺节 ## 方案")));
        assert_eq!(report.legacy, vec!["tasks/12/old_note.md".to_string()]);
        // Report-only: the command succeeds even with violations.
        run(cwd, &Schema::load(cwd).unwrap(), false).unwrap();
    }
}
