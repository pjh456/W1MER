//! `.w1mer/schema.yaml`: the type registry plus optional project gates.

use anyhow::{bail, Context, Result};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::Path;

use crate::util::PLANNING_DIR;

#[derive(Debug, Deserialize, Default)]
pub struct Schema {
    /// Accepted for forward compatibility; the CLI still uses `.w1mer`.
    #[serde(default)]
    #[allow(dead_code)]
    pub planning_dir: Option<String>,
    #[serde(default)]
    pub types: BTreeMap<String, TypeDef>,
    /// Declaration order from schema.yaml (lookup stays a sorted map).
    #[serde(skip)]
    pub order: Vec<String>,
    #[serde(default)]
    pub defaults: BTreeMap<String, BTreeMap<String, serde_yaml_ng::Value>>,
    /// Verification gates keyed by phase (see [`PHASES`]); any failure
    /// stops the phase.
    #[serde(default)]
    pub gates: BTreeMap<String, PhaseEntry>,
    /// Project-defined boundary actions (best effort): `hooks.batch_start`
    /// runs after the dirty check and before the artifact copy;
    /// `hooks.batch_end` runs after the gates pass. A failing hook warns
    /// with its command and exit code and never blocks the batch.
    #[serde(default)]
    pub hooks: BTreeMap<String, PhaseEntry>,
    /// File patterns hidden from `w1mer show` (lockfiles, generated blobs, ...).
    #[serde(default)]
    pub show_exclude: Vec<String>,
    /// Sections that `list`/`next` skip unless `--include-frozen` is passed.
    #[serde(default)]
    pub frozen_sections: Vec<String>,
    #[serde(default)]
    pub lang: Option<String>,
    /// Minimum CLI version this archive/skill pair requires.
    #[serde(default)]
    pub min_cli: Option<String>,
    /// `staleness` tuning: how many batch boundaries may pass before a doc
    /// whose anchors changed counts as suspicious.
    #[serde(default)]
    pub staleness: StalenessCfg,
    /// Per-role overrides for the task-side document skeletons (`plan`,
    /// `review`, `results`). A role absent here keeps its built-in template
    /// (see `cmd::sidecar`); a declared role replaces it whole.
    #[serde(default)]
    pub doc_templates: BTreeMap<String, DocTemplate>,
    /// `series:` — relocation dispositions for `relocate`, keyed by type
    /// name or by its directory (both spellings resolve). A declared series
    /// takes that path when the series directories retire into the task
    /// tree; an undeclared series keeps the attribution heuristic. This
    /// replaces the old hardcoded `perf`/`results` residual list.
    #[serde(default)]
    pub series: BTreeMap<String, SeriesDisposition>,
    /// Unknown keys are preserved on read (forward compatibility).
    #[serde(flatten)]
    #[allow(dead_code)]
    pub extra: BTreeMap<String, serde_yaml_ng::Value>,
}

/// One `doc_templates:` entry: the section structure and line/char budgets
/// of a task-side document role.
#[derive(Debug, Deserialize, Clone, Default)]
pub struct DocTemplate {
    /// Total line budget of the whole document. Frontmatter lines and
    /// `<!-- -->` comment lines do not count against it.
    #[serde(default = "default_doc_total_lines")]
    pub total_lines: usize,
    /// The required sections, in skeleton order.
    #[serde(default)]
    pub sections: Vec<DocSection>,
}

fn default_doc_total_lines() -> usize {
    60
}

/// One required section of a [`DocTemplate`]: a `## <heading>` slot with
/// its budget. An empty section is an unfilled slot and stays valid; the
/// budgets only bind once content appears.
#[derive(Debug, Deserialize, Clone, Default)]
pub struct DocSection {
    /// The exact `## ` heading text.
    pub heading: String,
    /// Maximum content lines in the section (non-comment, non-blank).
    #[serde(default)]
    pub max_lines: Option<usize>,
    /// Maximum list items (non-blank, non-comment lines).
    #[serde(default)]
    pub max_items: Option<usize>,
    /// Maximum characters per item, counted after trimming.
    #[serde(default)]
    pub max_item_chars: Option<usize>,
    /// The section holds a single word from this set; an unfilled slot is
    /// allowed, a filled one must match exactly.
    #[serde(default)]
    pub one_of: Vec<String>,
    /// Guidance printed as the slot's budget comment in the skeleton.
    #[serde(default)]
    pub hint: Option<String>,
}

/// One `series:` entry: where a series' docs go when the series
/// directories retire into the task tree (`relocate`).
#[derive(Debug, Deserialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum SeriesDisposition {
    /// Attribute every doc to a task and move it into the task tree.
    Task,
    /// Always land in the residual directory (`.w1mer/docs/<series>/`).
    Residual,
}

/// The lifecycle phases a `gates:`/`hooks:` table may key on.
pub const PHASES: [&str; 4] = ["batch_start", "batch_end", "role_start", "role_done"];

/// One phase's command table, in either of the two accepted shapes: a bare
/// list for every caller, or a role map whose `_` key applies to all roles.
#[derive(Debug, Deserialize, Clone, PartialEq, Eq)]
#[serde(untagged)]
pub enum PhaseEntry {
    /// `batch_start: ["cmd1", "cmd2"]`
    List(Vec<String>),
    /// `role_done: { _: ["shared"], implementer: ["cargo test"] }`
    ByRole(BTreeMap<String, Vec<String>>),
}

impl PhaseEntry {
    /// The commands of one invocation: the `_` shared commands first, then
    /// the named role's. A [`PhaseEntry::List`] applies to every role and
    /// always comes whole.
    pub fn resolve(&self, role: Option<&str>) -> Vec<&str> {
        match self {
            PhaseEntry::List(cmds) => cmds.iter().map(String::as_str).collect(),
            PhaseEntry::ByRole(map) => {
                let mut out: Vec<&str> = Vec::new();
                if let Some(shared) = map.get("_") {
                    out.extend(shared.iter().map(String::as_str));
                }
                if let Some(cmds) = role.and_then(|r| map.get(r)) {
                    out.extend(cmds.iter().map(String::as_str));
                }
                out
            }
        }
    }
}

/// `staleness:` block of schema.yaml; the batch-count threshold defaults to 3.
#[derive(Debug, Deserialize)]
pub struct StalenessCfg {
    #[serde(default = "default_staleness_batches")]
    pub batches: usize,
}

fn default_staleness_batches() -> usize {
    3
}

impl Default for StalenessCfg {
    fn default() -> Self {
        Self {
            batches: default_staleness_batches(),
        }
    }
}

#[derive(Debug, Deserialize, Clone, Default)]
pub struct TypeDef {
    pub dir: String,
    pub id: String,
    #[serde(default)]
    pub file: Option<String>,
    #[serde(default)]
    pub index: Vec<String>,
    #[serde(default)]
    pub states: Vec<String>,
    /// States counted as "open" by schedulers/list ordering.
    #[serde(default)]
    pub open_states: Vec<String>,
    /// States counted as "closed" (eligible for archive).
    #[serde(default)]
    pub closed_states: Vec<String>,
    #[serde(default)]
    pub domains: Vec<String>,
    /// Fill the parent task's empty `Doc` cell when this type is created with
    /// `--parent`. Defaults to the built-in `detail` behaviour; custom types
    /// (plan, rfc, ...) can opt in explicitly.
    #[serde(default)]
    pub link_to_task_doc: Option<bool>,
    #[serde(rename = "static", default)]
    pub static_items: Vec<String>,
    /// Scan subdirectories as well (adopting a legacy `explore/` tree).
    #[serde(default)]
    pub recursive: bool,
    /// Unknown keys are preserved on read (forward compatibility).
    #[serde(flatten)]
    #[allow(dead_code)]
    pub extra: BTreeMap<String, serde_yaml_ng::Value>,
}

impl TypeDef {
    pub fn file_pattern(&self) -> &str {
        self.file.as_deref().unwrap_or("{id}.md")
    }

    pub fn first_state(&self) -> &str {
        self.states.first().map(String::as_str).unwrap_or("todo")
    }

    /// Whether a new entry should be linked into its parent task's `Doc` cell.
    pub fn links_to_task_doc(&self, kind: &str) -> bool {
        self.link_to_task_doc.unwrap_or(kind == "detail")
    }

    /// Defaults keep the built-in W1MER task protocol when a project does not
    /// declare its own open/closed sets.
    pub fn is_open_state(&self, state: &str) -> bool {
        if self.open_states.is_empty() {
            matches!(state, "todo" | "issue")
        } else {
            self.open_states.iter().any(|s| s == state)
        }
    }

    pub fn is_closed_state(&self, state: &str) -> bool {
        if self.closed_states.is_empty() {
            matches!(state, "done" | "reviewed")
        } else {
            self.closed_states.iter().any(|s| s == state)
        }
    }
}

impl Schema {
    pub fn load(cwd: &Path) -> Result<Self> {
        let path = cwd.join(PLANNING_DIR).join("schema.yaml");
        if !path.exists() {
            bail!(
                "{}/{PLANNING_DIR}/schema.yaml not found (run 'w1mer init' first)",
                ""
            );
        }
        let text = std::fs::read_to_string(&path)
            .with_context(|| format!("cannot read {}", path.display()))?;
        let mut schema: Schema = serde_yaml_ng::from_str(&text)
            .with_context(|| format!("invalid {}", path.display()))?;
        // serde flattens the registry into a sorted map; recover document order
        // so `list`/`build` print types exactly as the schema declares them.
        if let Ok(serde_yaml_ng::Value::Mapping(m)) =
            serde_yaml_ng::from_str::<serde_yaml_ng::Value>(&text)
        {
            if let Some(serde_yaml_ng::Value::Mapping(types)) =
                m.get(serde_yaml_ng::Value::String("types".into()))
            {
                schema.order = types
                    .keys()
                    .filter_map(|k| k.as_str().map(str::to_string))
                    .collect();
            }
        }
        if schema.types.is_empty() {
            bail!("{} declares no types", path.display());
        }
        Ok(schema)
    }

    pub fn type_def(&self, name: &str) -> Result<&TypeDef> {
        self.types
            .get(name)
            .with_context(|| format!("unknown type '{name}'. Known: {}", self.type_names()))
    }

    /// Types in schema declaration order, falling back to sorted order.
    pub fn ordered_types(&self) -> Vec<(&String, &TypeDef)> {
        let mut out: Vec<(&String, &TypeDef)> = Vec::new();
        for name in &self.order {
            if let Some(t) = self.types.get(name) {
                out.push((self.types.get_key_value(name).map(|(k, _)| k).unwrap(), t));
            }
        }
        for (k, v) in &self.types {
            if !out.iter().any(|(n, _)| *n == k) {
                out.push((k, v));
            }
        }
        out
    }

    pub fn type_names(&self) -> String {
        self.types.keys().cloned().collect::<Vec<_>>().join(", ")
    }

    /// The declared disposition of the first key found in `series:`;
    /// `None` when the project declares nothing for this series (the
    /// caller then falls back to its own heuristic).
    pub fn series_disposition(&self, keys: &[&str]) -> Option<SeriesDisposition> {
        keys.iter()
            .filter_map(|k| self.series.get(*k).copied())
            .next()
    }

    fn default_flag(&self, cmd: &str, flag: &str) -> Option<&serde_yaml_ng::Value> {
        self.defaults.get(cmd).and_then(|m| m.get(flag))
    }

    /// `defaults.set.register_if_missing`, falling back to `fallback`.
    pub fn default_bool(&self, cmd: &str, flag: &str, fallback: bool) -> bool {
        match self.default_flag(cmd, flag) {
            Some(serde_yaml_ng::Value::Bool(b)) => *b,
            Some(serde_yaml_ng::Value::String(s)) => s == "true",
            _ => fallback,
        }
    }

    pub fn default_str(&self, cmd: &str, flag: &str) -> Option<String> {
        match self.default_flag(cmd, flag) {
            Some(serde_yaml_ng::Value::String(s)) => Some(s.clone()),
            Some(serde_yaml_ng::Value::Number(n)) => Some(n.to_string()),
            Some(serde_yaml_ng::Value::Bool(b)) => Some(b.to_string()),
            _ => None,
        }
    }

    pub fn zh(&self) -> bool {
        self.lang.as_deref() == Some("zh")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phase_entry_accepts_a_bare_list() {
        let entry: PhaseEntry = serde_yaml_ng::from_str("- a\n- b\n").unwrap();
        // A list applies to every role and always comes whole.
        assert_eq!(entry.resolve(None), vec!["a", "b"]);
        assert_eq!(entry.resolve(Some("implementer")), vec!["a", "b"]);
    }

    #[test]
    fn phase_entry_role_map_runs_shared_commands_first() {
        let entry: PhaseEntry =
            serde_yaml_ng::from_str("_:\n  - shared\nimplementer:\n  - cargo test\n").unwrap();
        // `_` alone when no role is given; shared commands precede the
        // named role's when one is.
        assert_eq!(entry.resolve(None), vec!["shared"]);
        assert_eq!(
            entry.resolve(Some("implementer")),
            vec!["shared", "cargo test"]
        );
        assert_eq!(entry.resolve(Some("reviewer")), vec!["shared"]);
    }

    #[test]
    fn phase_entry_role_map_without_shared_key() {
        let entry: PhaseEntry = serde_yaml_ng::from_str("explorer:\n  - x\n").unwrap();
        assert_eq!(entry.resolve(None), Vec::<&str>::new());
        assert_eq!(entry.resolve(Some("explorer")), vec!["x"]);
    }

    /// `gates:`/`hooks:` take the four-phase map in either shape.
    #[test]
    fn schema_gates_and_hooks_take_phase_maps() {
        let schema: Schema = serde_yaml_ng::from_str(
            "types:\n  task:\n    dir: tasks\n    id: \"{seq:02}\"\ngates:\n  batch_start:\n    - \"true\"\n  role_done:\n    _: [\"shared\"]\n    implementer: [\"cargo test\"]\n",
        )
        .unwrap();
        assert_eq!(schema.gates.len(), 2);
        assert_eq!(
            schema.gates["role_done"].resolve(Some("implementer")),
            vec!["shared", "cargo test"]
        );
        assert!(schema.hooks.is_empty());
    }
}
