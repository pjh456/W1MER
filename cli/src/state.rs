//! `.w1mer/STATE.json`: the batch ledger and role liveness.
//!
//! Machine-maintained. Every mutation takes `.w1mer/.lock` (advisory, cross
//! platform through `fs2`) and writes temp-file + rename, so readers never see
//! a torn file. `base`/`end` are first-write-wins, which is what makes the
//! sub-agent startup ritual idempotent.

use anyhow::{bail, Context, Result};
use fs2::FileExt;
use serde::{Deserialize, Serialize, Serializer};
use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};

use crate::util::{now_iso, PLANNING_DIR};

pub const STATE_NAME: &str = "STATE.json";
pub const LOCK_NAME: &str = ".lock";

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum BatchType {
    #[default]
    Main,
    Sub,
}

impl BatchType {
    pub fn as_str(self) -> &'static str {
        match self {
            BatchType::Main => "main",
            BatchType::Sub => "sub",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "main" => Some(BatchType::Main),
            "sub" => Some(BatchType::Sub),
            _ => None,
        }
    }

    /// Expected roles for the completeness gate.
    ///
    /// A sub batch is a single-fixer repair round; the next main-batch reviewer
    /// re-reviews the fix, so a sub batch must not require a reviewer of its own.
    pub fn expected_roles(self) -> &'static [&'static str] {
        match self {
            BatchType::Main => &["reviewer", "implementer", "explorer"],
            BatchType::Sub => &["fixer"],
        }
    }
}

impl Serialize for BatchType {
    fn serialize<S: Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        s.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for BatchType {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        let raw = String::deserialize(d)?;
        Ok(BatchType::parse(&raw).unwrap_or(BatchType::Main))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct RoleInfo {
    #[serde(default)]
    pub joined: bool,
    #[serde(default)]
    pub at: Option<String>,
    /// Strict completion: a legacy ledger without the field counts as not
    /// done; `joined` is never a fallback for it.
    #[serde(default)]
    pub done: bool,
    #[serde(default)]
    pub done_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskEntry {
    #[serde(rename = "type", default)]
    pub kind: BatchType,
    #[serde(default)]
    pub base: Option<String>,
    #[serde(default)]
    pub end: Option<String>,
    #[serde(default)]
    pub roles: BTreeMap<String, RoleInfo>,
    #[serde(default)]
    pub started: Option<String>,
    #[serde(default)]
    pub ended: Option<String>,
    #[serde(default)]
    pub delivered_by: Option<String>,
    #[serde(default)]
    pub missing_roles: Option<Vec<String>>,
    #[serde(default)]
    pub also_joined: Option<String>,
    /// Base commit the artifact copy was made for; the idempotence marker
    /// that keeps `ensure` re-entry from copying twice.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifacts_copied: Option<String>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

impl TaskEntry {
    pub fn new(kind: BatchType) -> Self {
        let mut roles = BTreeMap::new();
        for r in kind.expected_roles() {
            roles.insert((*r).to_string(), RoleInfo::default());
        }
        TaskEntry {
            kind,
            base: None,
            end: None,
            roles,
            started: Some(now_iso()),
            ended: None,
            delivered_by: None,
            missing_roles: None,
            also_joined: None,
            artifacts_copied: None,
            extra: BTreeMap::new(),
        }
    }

    pub fn missing_roles(&self) -> Vec<String> {
        self.kind
            .expected_roles()
            .iter()
            .filter(|r| !self.roles.get(**r).map(|i| i.joined).unwrap_or(false))
            .map(|r| (*r).to_string())
            .collect()
    }

    pub fn joined(&self, role: &str) -> bool {
        self.roles.get(role).map(|i| i.joined).unwrap_or(false)
    }

    /// Whether the role finished its work. Strict: `joined` alone is not done.
    pub fn done(&self, role: &str) -> bool {
        self.roles.get(role).map(|i| i.done).unwrap_or(false)
    }

    /// Expected roles that have not finished: the completeness criterion.
    /// A role that joined but never marked done still counts as not done.
    pub fn not_done_roles(&self) -> Vec<String> {
        self.kind
            .expected_roles()
            .iter()
            .filter(|r| !self.done(r))
            .map(|r| (*r).to_string())
            .collect()
    }

    /// Record how a main batch actually finished. Returns a warning, never blocks.
    pub fn annotate_delivery(&mut self) -> Option<String> {
        if self.kind != BatchType::Main {
            return None;
        }
        let fixer = self.joined("fixer");
        let missing = self.missing_roles();
        if fixer && !missing.is_empty() {
            self.delivered_by = Some("fixer".into());
            self.missing_roles = Some(missing.clone());
            return Some(format!(
                "main batch delivered by fixer (missing roles: {})",
                missing.join(", ")
            ));
        }
        if fixer {
            self.also_joined = Some("fixer".into());
            return None;
        }
        if !missing.is_empty() {
            self.delivered_by = Some("incomplete".into());
            return Some(format!(
                "main batch closed INCOMPLETE (missing roles: {})",
                missing.join(", ")
            ));
        }
        None
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct State {
    #[serde(default = "one")]
    pub version: u32,
    #[serde(default)]
    pub updated: Option<String>,
    #[serde(default)]
    pub current: Option<String>,
    #[serde(default)]
    pub tasks: BTreeMap<String, TaskEntry>,
}

fn one() -> u32 {
    1
}

impl Default for State {
    fn default() -> Self {
        State {
            version: 1,
            updated: None,
            current: None,
            tasks: BTreeMap::new(),
        }
    }
}

pub fn state_path(cwd: &Path) -> PathBuf {
    cwd.join(PLANNING_DIR).join(STATE_NAME)
}

/// Exclusive advisory lock held across a read-modify-write cycle.
pub struct Lock {
    _file: File,
}

pub fn lock(cwd: &Path) -> Result<Lock> {
    let dir = cwd.join(PLANNING_DIR);
    std::fs::create_dir_all(&dir).with_context(|| format!("cannot create {}", dir.display()))?;
    let path = dir.join(LOCK_NAME);
    let file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&path)
        .with_context(|| format!("cannot open lock {}", path.display()))?;
    file.lock_exclusive()
        .with_context(|| format!("cannot lock {}", path.display()))?;
    Ok(Lock { _file: file })
}

pub fn load(cwd: &Path) -> Result<State> {
    let path = state_path(cwd);
    if !path.exists() {
        return Ok(State::default());
    }
    let text = std::fs::read_to_string(&path)
        .with_context(|| format!("cannot read {}", path.display()))?;
    serde_json::from_str(&text).with_context(|| {
        format!(
            "{} is unreadable/corrupt (remove it and re-run)",
            path.display()
        )
    })
}

/// Find a task entry in the live ledger, falling back to the archive.
///
/// `archive` moves closed entries to `STATE_ARCHIVE.json`; `show`/`commits`
/// must keep working on those historical tasks.
pub fn find_entry(cwd: &Path, task: &str) -> Result<Option<TaskEntry>> {
    let st = load(cwd)?;
    if let Some(entry) = st.tasks.get(task) {
        return Ok(Some(entry.clone()));
    }
    let path = cwd.join(PLANNING_DIR).join("STATE_ARCHIVE.json");
    let Ok(text) = std::fs::read_to_string(&path) else {
        return Ok(None);
    };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else {
        return Ok(None);
    };
    let Some(entry) = value.get("tasks").and_then(|tasks| tasks.get(task)) else {
        return Ok(None);
    };
    Ok(serde_json::from_value(entry.clone()).ok())
}

/// Remove the task-state fields a pre-0.5.0 STATE.json may still carry
/// (state/effect/section/defer/doc live in the task files now). Returns how
/// many fields were stripped across all entries.
pub fn strip_task_fields(state: &mut State) -> usize {
    let mut n = 0usize;
    for entry in state.tasks.values_mut() {
        for key in crate::tasks::STATE_TASK_FIELDS {
            if entry.extra.remove(key).is_some() {
                n += 1;
            }
        }
    }
    n
}

pub fn save_locked(cwd: &Path, state: &mut State) -> Result<()> {
    state.updated = Some(now_iso());
    let path = state_path(cwd);
    let text = serde_json::to_string_pretty(state)? + "\n";
    crate::util::write_atomic(&path, &text)
}

/// Close the previous task and open `task`. Returns `Err` when the
/// completeness gate blocks moving on to an unrelated task.
pub fn start_task(
    state: &mut State,
    task: &str,
    kind: BatchType,
    head: &str,
    gate: bool,
) -> Result<()> {
    if let Some(prev) = state.current.clone() {
        if prev != task {
            // Gate first, mutate second: a refused start must not close the
            // previous task, or the missing role could never join afterwards.
            if gate {
                let missing = state
                    .tasks
                    .get(&prev)
                    .map(|e| e.missing_roles())
                    .unwrap_or_default();
                let is_repair = task.starts_with(&format!("{prev}."));
                if !missing.is_empty() && !is_repair {
                    bail!(
                        "previous task {prev} INCOMPLETE (missing roles: {}); \
                         repair it via sub-batch {prev}.1 before starting {task}",
                        missing.join(", ")
                    );
                }
            }
            if let Some(entry) = state.tasks.get_mut(&prev) {
                if entry.end.is_none() {
                    entry.end = Some(head.to_string());
                    entry.ended = Some(now_iso());
                    entry.annotate_delivery();
                }
            }
        }
    }

    let entry = state
        .tasks
        .entry(task.to_string())
        .or_insert_with(|| TaskEntry::new(kind));
    if entry.base.is_none() {
        entry.base = Some(head.to_string());
    }
    // An existing record keeps its recorded type (a repair sub-batch and a
    // main batch are not interchangeable); warn through the caller instead.
    state.current = Some(task.to_string());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_roundtrip_preserves_unknown_fields() {
        let text = r#"{"version":1,"current":"05","tasks":{"05":{"type":"sub","base":"abc","roles":{"reviewer":{"joined":true,"at":"x"}},"future_field":42}}}"#;
        let st: State = serde_json::from_str(text).unwrap();
        assert_eq!(st.current.as_deref(), Some("05"));
        assert_eq!(st.tasks["05"].kind, BatchType::Sub);
        assert_eq!(st.tasks["05"].extra["future_field"], 42);
        let out = serde_json::to_string(&st).unwrap();
        assert!(out.contains("future_field"));
        assert!(out.contains("\"type\":\"sub\""));
    }

    /// The strict done criterion: a legacy ledger without `done` counts as
    /// not done (no `joined` fallback), and the field survives a JSON
    /// roundtrip with its three-state view.
    #[test]
    fn role_done_roundtrip_and_three_state() {
        let text = r#"{"version":1,"tasks":{"05":{"type":"main","roles":{"reviewer":{"joined":true,"at":"x"},"implementer":{"joined":true,"at":"y","done":true,"done_at":"z"},"explorer":{}}}}}"#;
        let st: State = serde_json::from_str(text).unwrap();
        let entry = &st.tasks["05"];
        // A legacy role without the field: joined is never a done fallback.
        assert!(!entry.done("reviewer"));
        assert!(entry.done("implementer"));
        // Three-state view: reviewer working, implementer done, explorer missing.
        assert_eq!(
            entry.not_done_roles(),
            vec!["reviewer".to_string(), "explorer".to_string()]
        );
        let out = serde_json::to_string(entry).unwrap();
        assert!(out.contains("\"done\":true"), "{out}");
        assert!(out.contains("\"done_at\":\"z\""), "{out}");
        let back: TaskEntry = serde_json::from_str(&out).unwrap();
        assert!(back.done("implementer"));
        assert_eq!(back.roles["implementer"].done_at.as_deref(), Some("z"));
    }

    #[test]
    fn strip_task_fields_removes_the_legacy_task_state() {
        let text = r#"{"version":1,"tasks":{"05":{"type":"main","base":"abc","state":"done","effect":"实测","section":"bug","defer":2,"doc":"detail/x.md","future_field":42}}}"#;
        let mut st: State = serde_json::from_str(text).unwrap();
        assert_eq!(strip_task_fields(&mut st), 5);
        let entry = &st.tasks["05"];
        for key in crate::tasks::STATE_TASK_FIELDS {
            assert!(!entry.extra.contains_key(key), "{key} survived");
        }
        // Unrelated extra fields survive.
        assert_eq!(entry.extra["future_field"], 42);
        // A second pass is a no-op.
        assert_eq!(strip_task_fields(&mut st), 0);
    }

    #[test]
    fn completeness_gate() {
        let mut st = State::default();
        start_task(&mut st, "01", BatchType::Main, "aaaa", true).unwrap();
        // Same task again is idempotent.
        start_task(&mut st, "01", BatchType::Main, "bbbb", true).unwrap();
        assert_eq!(st.tasks["01"].base.as_deref(), Some("aaaa"));
        assert!(start_task(&mut st, "02", BatchType::Main, "cccc", true).is_err());
        // A repair sub-id is allowed past the gate.
        start_task(&mut st, "01.1", BatchType::Sub, "cccc", true).unwrap();
    }

    #[test]
    fn refused_start_leaves_previous_batch_open() {
        let mut st = State::default();
        start_task(&mut st, "01", BatchType::Main, "aaaa", true).unwrap();
        st.tasks
            .get_mut("01")
            .unwrap()
            .roles
            .get_mut("reviewer")
            .unwrap()
            .joined = true;

        assert!(start_task(&mut st, "02", BatchType::Main, "bbbb", true).is_err());

        let prev = &st.tasks["01"];
        assert!(prev.end.is_none(), "refused start closed the previous task");
        assert!(prev.delivered_by.is_none());
        // The missing roles can still join and finish the batch.
        for role in ["implementer", "explorer"] {
            st.tasks
                .get_mut("01")
                .unwrap()
                .roles
                .get_mut(role)
                .unwrap()
                .joined = true;
        }
        assert!(st.tasks["01"].missing_roles().is_empty());
    }

    #[test]
    fn sub_batch_only_expects_a_fixer() {
        assert_eq!(BatchType::Sub.expected_roles(), ["fixer"]);
    }
}
