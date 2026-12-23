//! `w1mer artifact-init` and the batch start copy engine.
//!
//! The registry (`.w1mer/artifact_registry.yaml`) is data: a list of copy
//! rules. `batch start` — and `batch ensure` for a task that never had a
//! copy —
//! evaluates them synchronously and copies the matches into the rule's
//! destination, replacing the previous generation. Readers then test the
//! committed build directly instead of building into the implementer's
//! shared `target/`.
//!
//! Idempotence is keyed on the batch ledger: the task entry records the base
//! commit the copy was made for, so re-entering the same batch (`ensure`)
//! never copies twice.

use anyhow::{bail, Context, Result};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::assets;
use crate::util::{write_atomic, PLANNING_DIR};
use crate::wstore;

pub const REGISTRY_NAME: &str = "artifact_registry.yaml";
pub const DEFAULT_DEST: &str = "/tmp/w1mer-artifacts";

/// What a rule does when its source matched nothing.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum OnEmpty {
    /// No match keeps the previous generation on disk (the default).
    KeepPrevious,
    /// No match wipes the destination.
    Wipe,
}

pub struct Rule {
    pub src: String,
    pub executable_only: bool,
    pub include: Vec<String>,
    pub exclude: Vec<String>,
    pub dest: PathBuf,
    pub on_empty: OnEmpty,
}

pub struct Registry {
    pub rules: Vec<Rule>,
    /// Complaints about unknown or odd keys; `doctor` surfaces them, the copy
    /// engine prints them. They never fail the parse.
    pub warnings: Vec<String>,
}

/// Parse the registry tolerantly: unknown top-level/rule keys are warnings,
/// not errors. Only a YAML parse failure is an error.
pub fn parse_registry(text: &str) -> Result<Registry> {
    let mut warnings = Vec::new();
    let value: serde_yaml_ng::Value =
        serde_yaml_ng::from_str(text).context("registry YAML does not parse")?;
    let mut rules = Vec::new();
    let Some(map) = value.as_mapping() else {
        bail!("registry root must be a mapping with a `rules` list");
    };
    for (k, _) in map {
        match k.as_str().unwrap_or("") {
            "version" | "rules" => {}
            other => warnings.push(format!("unknown top-level key {other:?}")),
        }
    }
    let rules_value = map
        .get(serde_yaml_ng::Value::String("rules".to_string()))
        .cloned();
    let items = match rules_value {
        None => vec![],
        Some(v) => match v.as_sequence() {
            Some(seq) => seq.to_vec(),
            None => {
                warnings.push("`rules` is not a list; treating it as empty".to_string());
                vec![]
            }
        },
    };
    for (i, item) in items.iter().enumerate() {
        let Some(rule_map) = item.as_mapping() else {
            warnings.push(format!("rule {i}: not a mapping; skipped"));
            continue;
        };
        for (k, _) in rule_map {
            match k.as_str().unwrap_or("") {
                "src" | "executable_only" | "include" | "exclude" | "dest" | "on_empty" => {}
                other => warnings.push(format!("rule {i}: unknown key {other:?}")),
            }
        }
        let src = match rule_map
            .get(serde_yaml_ng::Value::String("src".to_string()))
            .and_then(|v| v.as_str())
        {
            Some(s) => s.to_string(),
            None => {
                warnings.push(format!("rule {i}: no `src`; skipped"));
                continue;
            }
        };
        let get = |key: &str| {
            rule_map
                .get(serde_yaml_ng::Value::String(key.to_string()))
                .cloned()
        };
        let executable_only = match get("executable_only") {
            None => false,
            Some(v) => match v.as_bool() {
                Some(b) => b,
                None => {
                    warnings.push(format!("rule {i}: executable_only is not a boolean"));
                    false
                }
            },
        };
        let mut strings_of = |key: &str| -> Vec<String> {
            match get(key) {
                None => vec![],
                Some(v) => match v.as_sequence() {
                    Some(seq) => seq
                        .iter()
                        .filter_map(|x| x.as_str().map(str::to_string))
                        .collect(),
                    None => {
                        warnings.push(format!("rule {i}: {key} is not a list"));
                        vec![]
                    }
                },
            }
        };
        let include = strings_of("include");
        let exclude = strings_of("exclude");
        let dest = match get("dest").as_ref().and_then(|v| v.as_str()) {
            None => PathBuf::from(DEFAULT_DEST),
            Some(s) => PathBuf::from(s),
        };
        let on_empty = match get("on_empty").as_ref().and_then(|v| v.as_str()) {
            None => OnEmpty::KeepPrevious,
            Some("wipe") => OnEmpty::Wipe,
            Some("keep-previous") => OnEmpty::KeepPrevious,
            Some(other) => {
                warnings.push(format!(
                    "rule {i}: unknown on_empty {other:?}; using keep-previous"
                ));
                OnEmpty::KeepPrevious
            }
        };
        rules.push(Rule {
            src,
            executable_only,
            include,
            exclude,
            dest,
            on_empty,
        });
    }
    Ok(Registry { rules, warnings })
}

/// `w1mer artifact-init`: write the embedded template to
/// `.w1mer/artifact_registry.yaml`.
pub fn run_init(cwd: &Path) -> Result<()> {
    let dir = cwd.join(PLANNING_DIR);
    if !dir.is_dir() {
        bail!("{PLANNING_DIR}/ not found; run `w1mer init` first");
    }
    let path = dir.join(REGISTRY_NAME);
    if path.exists() {
        bail!("{} already exists", path.display());
    }
    let text = std::str::from_utf8(assets::ARTIFACT_REGISTRY).context("template is not UTF-8")?;
    write_atomic(&path, text)?;
    println!(
        "wrote {PLANNING_DIR}/{REGISTRY_NAME} — fill the rules in, \
         then batch start copies them"
    );
    wstore::commit_paths(cwd, "artifact-init: scaffold registry", &[path]);
    Ok(())
}

fn has_glob_meta(s: &str) -> bool {
    s.contains(['*', '?'])
}

/// Compile one path component's glob (`*` within a name, `?` one char, `**`
/// any depth) into an anchored regex.
fn glob_re(pattern: &str) -> Result<regex::Regex> {
    let mut out = String::from("^");
    let mut chars = pattern.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '*' => {
                if chars.peek() == Some(&'*') {
                    chars.next();
                    out.push_str(".*");
                } else {
                    out.push_str("[^/]*");
                }
            }
            '?' => out.push_str("[^/]"),
            c => out.push_str(&regex::escape(&c.to_string())),
        }
    }
    out.push('$');
    regex::Regex::new(&out).with_context(|| format!("bad glob {pattern:?}"))
}

fn push_files_under(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            push_files_under(&p, out);
        } else if p.is_file() {
            out.push(p);
        }
    }
}

fn push_dirs_under(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            out.push(p.clone());
            push_dirs_under(&p, out);
        }
    }
}

/// Files under `root` matching the glob `pattern` (project-relative,
/// `/`-separated). A matched directory contributes its whole subtree; a
/// matched file contributes itself. Sorted and deduplicated.
pub fn glob_files(root: &Path, pattern: &str) -> Result<Vec<PathBuf>> {
    let mut dirs: Vec<PathBuf> = vec![root.to_path_buf()];
    let mut files_out: Vec<PathBuf> = Vec::new();
    for comp in pattern.split('/').filter(|c| !c.is_empty()) {
        let mut next: Vec<PathBuf> = Vec::new();
        if comp == "**" {
            // The component spans any depth: every descendant directory
            // continues the walk; files are collected from them at the end.
            for d in &dirs {
                push_dirs_under(d, &mut next);
            }
        } else if !has_glob_meta(comp) {
            for d in &dirs {
                let p = d.join(comp);
                if p.is_dir() {
                    next.push(p);
                } else if p.is_file() {
                    files_out.push(p);
                }
            }
        } else {
            let re = glob_re(comp)?;
            for d in &dirs {
                let Ok(rd) = std::fs::read_dir(d) else {
                    continue;
                };
                for e in rd.flatten() {
                    if re.is_match(&e.file_name().to_string_lossy()) {
                        next.push(e.path());
                    }
                }
            }
        }
        dirs = next;
    }
    for d in &dirs {
        if d.is_dir() {
            push_files_under(d, &mut files_out);
        } else if d.is_file() {
            files_out.push(d.clone());
        }
    }
    files_out.sort();
    files_out.dedup();
    Ok(files_out)
}

/// Windows has no executable bit; fall back to the usual executable
/// extensions. Unix checks the mode bits.
fn is_executable(p: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(p)
            .map(|m| m.permissions().mode() & 0o111 != 0)
            .unwrap_or(false)
    }
    #[cfg(not(unix))]
    {
        let _ = p;
        matches!(
            p.extension().and_then(|e| e.to_str()),
            Some("exe" | "bat" | "cmd" | "ps1" | "com")
        )
    }
}

fn pat_match(pattern: &str, rel: &str, name: &str) -> bool {
    glob_re(pattern)
        .map(|re| re.is_match(rel) || re.is_match(name))
        .unwrap_or(false)
}

fn keep(f: &Path, rel: &Path, rule: &Rule) -> bool {
    if rule.executable_only && !is_executable(f) {
        return false;
    }
    let rel_s = rel.to_string_lossy();
    let name = f.file_name().and_then(|n| n.to_str()).unwrap_or("");
    if !rule.include.is_empty() && !rule.include.iter().any(|p| pat_match(p, &rel_s, name)) {
        return false;
    }
    !rule.exclude.iter().any(|p| pat_match(p, &rel_s, name))
}

/// Copy the registry's artifacts for a batch. `already` skips the whole copy
/// when the ledger records that this batch's base commit was copied before
/// (`ensure` re-entry must not copy twice). A missing registry is a no-op;
/// an unreadable one warns and skips.
pub fn copy_for_batch(cwd: &Path, already: bool) -> Result<()> {
    if already {
        return Ok(());
    }
    let path = cwd.join(PLANNING_DIR).join(REGISTRY_NAME);
    if !path.is_file() {
        return Ok(());
    }
    let text = std::fs::read_to_string(&path)
        .with_context(|| format!("cannot read {}", path.display()))?;
    let reg = parse_registry(&text).with_context(|| {
        format!(
            "{} is unreadable; batch start skips the copy",
            path.display()
        )
    })?;
    // dest -> (project-relative path, source file), in rule order.
    let mut plans: BTreeMap<PathBuf, Vec<(PathBuf, PathBuf)>> = BTreeMap::new();
    for (i, rule) in reg.rules.iter().enumerate() {
        let files = glob_files(cwd, &rule.src)
            .with_context(|| format!("rule {i}: bad src glob {:?}", rule.src))?;
        let kept: Vec<PathBuf> = files
            .into_iter()
            .filter(|f| {
                let rel = f.strip_prefix(cwd).unwrap_or(f);
                keep(f, rel, rule)
            })
            .collect();
        if kept.is_empty() {
            match rule.on_empty {
                OnEmpty::KeepPrevious => {
                    eprintln!(
                        "artifact rule {i} ({}): no match; keeping the previous generation",
                        rule.src
                    );
                    continue;
                }
                OnEmpty::Wipe => {
                    plans.entry(rule.dest.clone()).or_default();
                    continue;
                }
            }
        }
        plans
            .entry(rule.dest.clone())
            .or_default()
            .extend(kept.into_iter().map(|src| {
                let rel = src.strip_prefix(cwd).unwrap_or(&src).to_path_buf();
                (rel, src)
            }));
    }
    for (dest, files) in &plans {
        // One generation per destination: remove the previous one first.
        if dest.exists() {
            std::fs::remove_dir_all(dest)
                .with_context(|| format!("cannot clear {}", dest.display()))?;
        }
        std::fs::create_dir_all(dest)
            .with_context(|| format!("cannot create {}", dest.display()))?;
        for (rel, src) in files {
            let dst = dest.join(rel);
            if let Some(parent) = dst.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::copy(src, &dst)
                .with_context(|| format!("cannot copy {} to {}", src.display(), dst.display()))?;
        }
        println!(
            "artifacts: copied {} file(s) into {}",
            files.len(),
            dest.display()
        );
    }
    for w in &reg.warnings {
        eprintln!("warning: artifact registry: {w}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_rules_and_warns_on_unknown_keys() {
        let text = "version: 1\nfuture: 2\nrules:\n  - src: target/debug/deps\n    executable_only: true\n    weird: 1\n  - executable_only: true\n";
        let reg = parse_registry(text).unwrap();
        assert_eq!(reg.rules.len(), 1);
        assert_eq!(reg.rules[0].src, "target/debug/deps");
        assert!(reg.rules[0].executable_only);
        assert_eq!(reg.rules[0].dest, PathBuf::from(DEFAULT_DEST));
        assert_eq!(reg.rules[0].on_empty, OnEmpty::KeepPrevious);
        assert!(reg.warnings.iter().any(|w| w.contains("future")));
        assert!(reg.warnings.iter().any(|w| w.contains("weird")));
        assert!(reg.warnings.iter().any(|w| w.contains("no `src`")));
    }

    #[test]
    fn rejects_broken_yaml() {
        assert!(parse_registry("rules: [oops").is_err());
    }

    #[test]
    fn glob_files_covers_literal_dirs_and_globs() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::create_dir_all(root.join("target/debug/deps")).unwrap();
        std::fs::write(root.join("target/debug/deps/a-test"), "x").unwrap();
        std::fs::write(root.join("target/debug/deps/b-test"), "x").unwrap();
        std::fs::write(root.join("target/debug/deps/c.d"), "x").unwrap();
        std::fs::create_dir_all(root.join("target/release")).unwrap();
        std::fs::write(root.join("target/release/app"), "x").unwrap();

        let literal = glob_files(root, "target/debug/deps").unwrap();
        assert_eq!(literal.len(), 3);
        let glob = glob_files(root, "target/debug/deps/*-test").unwrap();
        assert_eq!(glob.len(), 2);
        let deep = glob_files(root, "target/**/*.d").unwrap();
        assert_eq!(deep.len(), 1);
        let file = glob_files(root, "target/release/app").unwrap();
        assert_eq!(file.len(), 1);
        assert!(glob_files(root, "target/missing/*").unwrap().is_empty());
    }
}
