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
