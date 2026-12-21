//! Task-side document roles: `plan.md` / `review.md` / `results.md` living
//! in a task's directory, beside its `task.toml`.
//!
//! A role's skeleton comes from the schema's `doc_templates` block; a role
//! the schema does not declare keeps the built-in template below. The same
//! template drives the skeleton (`skeleton`) and the write-path / lint
//! validation (`validate`), so what `new` generates is exactly what `lint`
//! accepts.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use crate::schema::{DocSection, DocTemplate, Schema};
use crate::tasks;

/// The task-side roles `w1mer new` materializes into a task directory.
pub const ROLES: [&str; 3] = ["plan", "review", "results"];

fn sec(heading: &str, hint: &str) -> DocSection {
    DocSection {
        heading: heading.to_string(),
        hint: Some(hint.to_string()),
        ..Default::default()
    }
}

/// The built-in skeleton of one role. Consumer projects override per role
/// through `doc_templates:` in schema.yaml.
pub fn builtin_template(role: &str) -> DocTemplate {
    match role {
        "plan" => DocTemplate {
            total_lines: 60,
            sections: vec![
                DocSection {
                    max_lines: Some(3),
                    ..sec("结论", "≤3 行：现状一句，目标一句")
                },
                DocSection {
                    max_items: Some(8),
                    max_item_chars: Some(40),
                    ..sec("方案", "≤8 条，每条 ≤40 字")
                },
                DocSection {
                    max_lines: Some(6),
                    ..sec("改动面", "≤6 行，每行「文件: 改什么」")
                },
                DocSection {
                    max_items: Some(4),
                    ..sec("验证", "≤4 条，每条「命令 → 通过标准」")
                },
            ],
        },
        "review" => DocTemplate {
            total_lines: 40,
            sections: vec![
                DocSection {
                    one_of: vec!["pass".into(), "issue".into(), "fail".into()],
                    ..sec("判定", "一词：pass | issue | fail")
                },
                DocSection {
                    max_items: Some(10),
                    max_item_chars: Some(60),
                    ..sec("问题清单", "≤10 条，每条一行「P级 | 文件:符号 | ≤60 字」")
                },
                sec("证据", "每问题一条探针命令，输出 ≤2 行"),
            ],
        },
        // results and any unknown role: the tight log shape.
        _ => DocTemplate {
            total_lines: 20,
            sections: vec![
                DocSection {
                    max_lines: Some(1),
                    ..sec("效果", "1 行结论")
                },
                DocSection {
                    max_lines: Some(10),
                    ..sec("数据", "≤10 行，「指标|前|后」")
                },
            ],
        },
    }
}

/// The template of one role: the schema's `doc_templates` override when the
/// project declares it, the built-in otherwise.
pub fn template_for(schema: &Schema, role: &str) -> DocTemplate {
    schema
        .doc_templates
        .get(role)
        .cloned()
        .unwrap_or_else(|| builtin_template(role))
}

/// The skeleton text of one role: every section heading followed by its
/// budget as a `<!-- -->` comment. Comment lines never count against the
/// budgets, so a fresh skeleton is always valid.
pub fn skeleton(role: &str, tpl: &DocTemplate) -> String {
    let mut out = format!(
        "<!-- {role}.md 总预算 {} 行；注释行不计入预算 -->\n",
        tpl.total_lines
    );
    for s in &tpl.sections {
        out.push_str(&format!("\n## {}\n", s.heading));
        let hint = s.hint.clone().unwrap_or_else(|| section_hint(s));
        out.push_str(&format!("<!-- {hint} -->\n"));
    }
    out
}

/// The budget comment derived from a section's constraints (used when a
/// schema override carries no explicit hint).
fn section_hint(s: &DocSection) -> String {
    if !s.one_of.is_empty() {
        return format!("一词：{}", s.one_of.join(" | "));
    }
    match (s.max_items, s.max_item_chars, s.max_lines) {
        (Some(n), Some(c), _) => format!("≤{n} 条，每条 ≤{c} 字"),
        (Some(n), None, _) => format!("≤{n} 条"),
        (None, _, Some(n)) => format!("≤{n} 行"),
        _ => "填写".to_string(),
    }
}

/// One validation failure with its 1-based file line; `line == 0` marks a
/// structural failure (a missing section) with no line.
#[derive(Debug, Clone, PartialEq)]
pub struct Violation {
    pub line: usize,
    pub msg: String,
}

impl std::fmt::Display for Violation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.line == 0 {
            write!(f, "{}", self.msg)
        } else {
            write!(f, "第 {} 行：{}", self.line, self.msg)
        }
    }
}

/// Validate one document text against a role template. The checks mirror
/// the title/effect budget pipeline: missing sections, total and per-section
/// line overruns, item overruns, item char overruns, a wrong `one_of` word,
/// and prose outside any section. Frontmatter and `<!-- -->` comment lines
/// are exempt from every count.
pub fn validate(text: &str, tpl: &DocTemplate) -> Vec<Violation> {
    let mut out = Vec::new();
    let normalized = text.replace("\r\n", "\n");
    let lines: Vec<&str> = normalized.split('\n').collect();

    // Split off a leading frontmatter block: it is identity, not content.
    let mut start = 0usize;
    if lines.first().map(|l| l.trim_end()) == Some("---") {
        if let Some(pos) = lines[1..].iter().position(|l| l.trim_end() == "---") {
            start = pos + 2;
        }
    }

    // Total budget: every non-comment line from the content start on.
    let mut counted = 0usize;
    for (i, line) in lines.iter().enumerate().skip(start) {
        if is_comment(line) {
            continue;
        }
        counted += 1;
        if counted > tpl.total_lines {
            out.push(Violation {
                line: i + 1,
                msg: format!(
                    "总行数超预算：预算 {} 行，本行是第 {} 行",
                    tpl.total_lines, counted
                ),
            });
            break;
        }
    }

    // Sections: locate each template heading; content runs to the next one.
    let headings: Vec<(usize, String)> = lines
        .iter()
        .enumerate()
        .skip(start)
        .filter(|(_, l)| l.starts_with("## "))
        .map(|(i, l)| (i, l[3..].trim().to_string()))
        .collect();
    let first_heading = headings.first().map(|(i, _)| *i);

    // Prose outside slots: real content before the first `## ` heading.
    if let Some(first) = first_heading {
        for (i, line) in lines.iter().enumerate().take(first).skip(start) {
            if !is_comment(line) && !line.trim().is_empty() {
                out.push(Violation {
                    line: i + 1,
                    msg: "槽外散文：内容写进 ## 节，节外只留注释".to_string(),
                });
            }
        }
    }

    for s in &tpl.sections {
        let Some(hpos) = headings.iter().position(|(_, h)| h == &s.heading) else {
            out.push(Violation {
                line: 0,
                msg: format!("缺节 ## {}", s.heading),
            });
            continue;
        };
        // Content runs from the heading to the next heading (or EOF).
        let hline = headings[hpos].0;
        let end = headings
            .get(hpos + 1)
            .map(|(i, _)| *i)
            .unwrap_or(lines.len());
        let mut content: Vec<usize> = Vec::new(); // line indices, non-comment, non-blank
        for (i, line) in lines.iter().enumerate().take(end).skip(hline + 1) {
            if !is_comment(line) && !line.trim().is_empty() {
                content.push(i);
            }
        }
        let items: Vec<usize> = content.clone();

        if let Some(max) = s.max_lines {
            if content.len() > max {
                out.push(Violation {
                    line: content[max] + 1,
                    msg: format!("## {} 超行数：预算 {max} 行", s.heading),
                });
            }
        }
        if let Some(max) = s.max_items {
            if items.len() > max {
                out.push(Violation {
                    line: items[max] + 1,
                    msg: format!("## {} 超条数：预算 {max} 条", s.heading),
                });
            }
        }
        if let Some(max) = s.max_item_chars {
            for i in items.iter().take(s.max_items.unwrap_or(usize::MAX)) {
                let n = lines[*i].trim().chars().count();
                if n > max {
                    out.push(Violation {
                        line: i + 1,
                        msg: format!(
                            "## {} 第 {} 条超字数：{} 字（预算 {max}）",
                            s.heading,
                            items.iter().position(|x| x == i).unwrap() + 1,
                            n
                        ),
                    });
                }
            }
        }
        if !s.one_of.is_empty() && !items.is_empty() {
            if items.len() > 1 {
                out.push(Violation {
                    line: items[1] + 1,
                    msg: format!("## {} 只允许一词（pass | issue | fail）", s.heading),
                });
            }
            let word = lines[items[0]].trim();
            if !s.one_of.iter().any(|w| w == word) {
                out.push(Violation {
                    line: items[0] + 1,
                    msg: format!(
                        "## {} 的值 {word:?} 不在 [{}]",
                        s.heading,
                        s.one_of.join(", ")
                    ),
                });
            }
        }
    }
    out
}

fn is_comment(line: &str) -> bool {
    line.trim_start().starts_with("<!--")
}

/// The next free slot file of a role in a task directory: `plan.md`, then
/// `plan-2.md`, `plan-3.md`, ...
pub fn next_slot(task_dir: &Path, role: &str) -> PathBuf {
    let mut n = 1usize;
    loop {
        let name = if n == 1 {
            format!("{role}.md")
        } else {
            format!("{role}-{n}.md")
        };
        let p = task_dir.join(&name);
        if !p.exists() {
            return p;
        }
        n += 1;
    }
}

/// The role a slot filename carries (`plan-2.md` -> `plan`).
pub fn role_of_file(name: &str) -> Option<&'static str> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let re = RE.get_or_init(|| regex::Regex::new(r"^(plan|review|results)(-\d+)?\.md$").unwrap());
    let caps = re.captures(name)?;
    ROLES
        .iter()
        .copied()
        .find(|r| caps[1].to_lowercase() == **r)
}

/// One sidecar document found in the live task tree.
#[derive(Debug, Clone)]
pub struct Sidecar {
    /// Owning task id (the path-derived one).
    pub task: String,
    pub role: &'static str,
    /// `.w1mer/`-relative path (`tasks/204/plan.md`).
    pub rel: String,
    pub path: PathBuf,
}

/// Every slot file in the live `tasks/` tree, sorted by path.
pub fn walk_all(cwd: &Path) -> Vec<Sidecar> {
    let root = cwd.join(crate::util::PLANNING_DIR);
    let mut out = Vec::new();
    let Ok(files) = tasks::walk_files(&root.join(tasks::TASKS_DIR)) else {
        return out;
    };
    for f in files {
        let Some(dir) = f.path.parent() else { continue };
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        let mut names: Vec<String> = entries
            .flatten()
            .filter_map(|e| {
                let p = e.path();
                p.is_file()
                    .then(|| p.file_name().and_then(|n| n.to_str()).map(str::to_string))?
            })
            .collect();
        names.sort();
        for name in names {
            let Some(role) = role_of_file(&name) else {
                continue;
            };
            let path = dir.join(&name);
            let rel = path
                .strip_prefix(&root)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            out.push(Sidecar {
                task: f.id.clone(),
                role,
                rel,
                path,
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_templates_match_the_spec_budgets() {
        let plan = builtin_template("plan");
        assert_eq!(plan.total_lines, 60);
        let heads: Vec<&str> = plan.sections.iter().map(|s| s.heading.as_str()).collect();
        assert_eq!(heads, vec!["结论", "方案", "改动面", "验证"]);
        assert_eq!(plan.sections[0].max_lines, Some(3));
        assert_eq!(plan.sections[1].max_items, Some(8));
        assert_eq!(plan.sections[1].max_item_chars, Some(40));

        let review = builtin_template("review");
        assert_eq!(review.total_lines, 40);
        assert_eq!(review.sections[0].one_of, vec!["pass", "issue", "fail"]);

        let results = builtin_template("results");
        assert_eq!(results.total_lines, 20);
        assert_eq!(results.sections[0].max_lines, Some(1));
        assert_eq!(results.sections[1].max_lines, Some(10));
    }

    #[test]
    fn skeleton_is_valid_and_budget_comments_survive() {
        for role in ROLES {
            let tpl = builtin_template(role);
            let text = skeleton(role, &tpl);
            let v = validate(&text, &tpl);
            assert!(v.is_empty(), "{role}: {v:?}");
            assert!(text.contains("总预算"));
            assert!(text.contains(&format!("## {}", tpl.sections[0].heading)));
        }
    }

    #[test]
    fn validate_catches_the_four_violation_kinds() {
        let tpl = builtin_template("review");
        // Missing section + prose outside slots.
        let text = "开场白不在任何节里\n\n## 判定\npass\n\n## 证据\n探针\n";
        let v = validate(text, &tpl);
        assert!(v.iter().any(|x| x.msg.contains("缺节 ## 问题清单")));
        assert!(v.iter().any(|x| x.msg.contains("槽外散文") && x.line == 1));

        // one_of wrong word and item char overrun.
        let long = "题".repeat(61);
        let text =
            format!("## 判定\nmaybe\n\n## 问题清单\n- P1 | a.rs:f | {long}\n\n## 证据\nok\n");
        let v = validate(&text, &tpl);
        assert!(v.iter().any(|x| x.msg.contains("不在 [pass, issue, fail]")));
        assert!(v.iter().any(|x| x.msg.contains("超字数")));

        // Total budget: 40 lines for review, one line per filler section.
        let mut text = String::from("## 判定\npass\n\n## 问题清单\n- a\n\n## 证据\n");
        for i in 0..40 {
            text.push_str(&format!("行{i}\n"));
        }
        let v = validate(&text, &tpl);
        assert!(v.iter().any(|x| x.msg.contains("总行数超预算")));
    }

    #[test]
    fn frontmatter_and_comments_stay_out_of_the_counts() {
        let tpl = builtin_template("results");
        // 10 data lines + 4 structural lines = 14, inside the 20-line
        // budget; frontmatter and comments sit outside every count.
        let mut text = String::from("---\nid: X\ntask: 01\n---\n");
        text.push_str("<!-- 注释不计 -->\n## 效果\n结论一行\n\n## 数据\n");
        for i in 0..10 {
            text.push_str(&format!("m{i}|1|2\n"));
        }
        assert!(validate(&text, &tpl).is_empty());
        // Past the total budget the overrun line is reported (the section
        // budget trips along with it — both are real violations).
        for i in 0..7 {
            text.push_str(&format!("filler{i}\n"));
        }
        let v = validate(&text, &tpl);
        assert!(v.iter().any(|x| x.msg.contains("总行数超预算")));
    }

    #[test]
    fn slots_number_up_and_roles_round_trip() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        assert_eq!(next_slot(dir, "plan"), dir.join("plan.md"));
        std::fs::write(dir.join("plan.md"), "x").unwrap();
        assert_eq!(next_slot(dir, "plan"), dir.join("plan-2.md"));
        assert_eq!(role_of_file("plan-2.md"), Some("plan"));
        assert_eq!(role_of_file("review.md"), Some("review"));
        assert_eq!(role_of_file("results-3.md"), Some("results"));
        assert_eq!(role_of_file("task.toml"), None);
        assert_eq!(role_of_file("plain.md"), None);
    }
}
