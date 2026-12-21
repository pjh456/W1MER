//! Embedded skill assets: project templates and host agent definitions.
//!
//! The binary is self-contained: `init` and `install` never read the skill
//! directory, so a downloaded release works with no external file tree.

pub struct Asset {
    /// Path relative to the templates root (`w1mer/templates/`).
    pub path: &'static str,
    pub bytes: &'static [u8],
}

macro_rules! tpl {
    ($rel:literal) => {
        Asset {
            path: $rel,
            bytes: include_bytes!(concat!("../../w1mer/templates/", $rel)),
        }
    };
}

macro_rules! host {
    ($rel:literal) => {
        Asset {
            path: $rel,
            bytes: include_bytes!(concat!("../../w1mer/hosts/", $rel)),
        }
    };
}

pub const SCHEMA: &[u8] = include_bytes!("../../w1mer/templates/schema.yaml");

/// Template for `.w1mer/artifact_registry.yaml`, written by `artifact-init`.
pub const ARTIFACT_REGISTRY: &[u8] =
    include_bytes!("../../w1mer/templates/w1mer/artifact_registry.yaml");

pub static TEMPLATES: &[Asset] = &[
    tpl!("w1mer/ROADMAP.md"),
    tpl!("w1mer/bug_reason/INDEX.md"),
    tpl!("w1mer/codebase/CONVENTIONS.md"),
    tpl!("w1mer/codebase/INDEX.md"),
    tpl!("w1mer/codebase/STACK.md"),
    tpl!("w1mer/codebase/STRUCTURE.md"),
    tpl!("w1mer/detail/CHANGES.md"),
    tpl!("w1mer/detail/INDEX.md"),
    tpl!("w1mer/performance/INDEX.md"),
    tpl!("w1mer/results/INDEX.md"),
    tpl!("w1mer/review/INDEX.md"),
];

/// `(host, relative path inside the host's agent dir, bytes)`.
pub static HOST_AGENTS: &[(&str, &str, &[u8])] = &[
    (
        "opencode",
        "explorer.md",
        host!("opencode/agent/explorer.md").bytes,
    ),
    (
        "opencode",
        "fixer.md",
        host!("opencode/agent/fixer.md").bytes,
    ),
    (
        "opencode",
        "implementer.md",
        host!("opencode/agent/implementer.md").bytes,
    ),
    (
        "opencode",
        "mapper.md",
        host!("opencode/agent/mapper.md").bytes,
    ),
    (
        "opencode",
        "reviewer.md",
        host!("opencode/agent/reviewer.md").bytes,
    ),
    (
        "claude-code",
        "w1mer-explorer.md",
        host!("claude-code/agents/w1mer-explorer.md").bytes,
    ),
    (
        "claude-code",
        "w1mer-fixer.md",
        host!("claude-code/agents/w1mer-fixer.md").bytes,
    ),
    (
        "claude-code",
        "w1mer-implementer.md",
        host!("claude-code/agents/w1mer-implementer.md").bytes,
    ),
    (
        "claude-code",
        "w1mer-mapper.md",
        host!("claude-code/agents/w1mer-mapper.md").bytes,
    ),
    (
        "claude-code",
        "w1mer-reviewer.md",
        host!("claude-code/agents/w1mer-reviewer.md").bytes,
    ),
    (
        "codex",
        "w1mer-explorer.toml",
        host!("codex/agents/w1mer-explorer.toml").bytes,
    ),
    (
        "codex",
        "w1mer-fixer.toml",
        host!("codex/agents/w1mer-fixer.toml").bytes,
    ),
    (
        "codex",
        "w1mer-implementer.toml",
        host!("codex/agents/w1mer-implementer.toml").bytes,
    ),
    (
        "codex",
        "w1mer-mapper.toml",
        host!("codex/agents/w1mer-mapper.toml").bytes,
    ),
    (
        "codex",
        "w1mer-reviewer.toml",
        host!("codex/agents/w1mer-reviewer.toml").bytes,
    ),
];

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    /// The generated host files are committed because the binary embeds them.
    /// This guards the other direction: `assets::HOST_AGENTS` must stay in
    /// lockstep with the hand-edited roles and the shared snippets manifest.
    #[test]
    fn embedded_host_agents_match_role_snippets() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../w1mer");
        let manifest: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(root.join("hosts/agents.json")).unwrap())
                .unwrap();
        let snippets = manifest["snippets"].as_object().unwrap();

        let mut bodies: BTreeMap<String, String> = BTreeMap::new();
        for role in manifest["roles"].as_object().unwrap().keys() {
            // Windows checkouts may use CRLF (`core.autocrlf`), while the
            // sources are stored and embedded with LF. Normalize both sides so
            // the comparison is about content, not line endings.
            let text = std::fs::read_to_string(root.join("roles").join(format!("{role}.md")))
                .unwrap()
                .replace("\r\n", "\n");
            let mut body = text.trim_start_matches('\n').to_string();
            for (key, value) in snippets {
                let snippet = value
                    .as_str()
                    .expect("snippet must be a string")
                    .replace("\r\n", "\n");
                body = body.replace(&format!("{{{{{key}}}}}"), &snippet);
            }
            assert!(
                !body.contains("{{"),
                "role {role} still has an unexpanded placeholder"
            );
            bodies.insert(role.clone(), body);
        }

        for (host, rel, bytes) in HOST_AGENTS {
            let role = match *host {
                "opencode" => rel.strip_suffix(".md").unwrap(),
                "claude-code" => rel
                    .strip_prefix("w1mer-")
                    .and_then(|r| r.strip_suffix(".md"))
                    .unwrap(),
                "codex" => rel
                    .strip_prefix("w1mer-")
                    .and_then(|r| r.strip_suffix(".toml"))
                    .unwrap(),
                other => panic!("unknown host {other}"),
            };
            let body = bodies
                .get(role)
                .unwrap_or_else(|| panic!("no role body for {role}"));
            let text = std::str::from_utf8(bytes).unwrap().replace("\r\n", "\n");
            assert!(
                text.contains(body.as_str()),
                "{host}/{rel} does not embed the expanded body of role {role}"
            );
            assert!(
                !text.contains("{{"),
                "{host}/{rel} has an unexpanded placeholder"
            );
        }
    }
}
