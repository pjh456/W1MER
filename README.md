# W1MER

[![License: MITNC-1.0](https://img.shields.io/badge/License-MITNC--1.0-red.svg)](https://github.com/pjh456/W1MER/blob/main/LICENSE)

*Only one Writer, Many Explorers Read*

**English** | [中文](docs/README-zh.md)

**W1MER** is an orchestration paradigm for long-running autonomous agent
teams working on a shared codebase.

Named after the classic SWMR (Single Writer / Multiple Readers) concurrency
model, it constrains multi-agent parallelism with two hard rules:

- **One writer at a time.** A single implementer owns compilation and commits
  (compile exclusivity). No two agents build or write code concurrently.
- **Many readers in parallel.** Explorers and reviewers are read-only and
  run in parallel batches — investigation and review never wait for the
  compiler.

## Install

```sh
curl -fsSL https://raw.githubusercontent.com/pjh456/W1MER/main/install.sh | sh
w1mer install --host all   # copy the embedded agent definitions + put the CLI on PATH
```

The CLI is a single Rust binary with the templates and host agent definitions
compiled in, so it works without Python and without the skill directory.
`w1mer install` copies the agent definitions into each host's directory
(opencode → `~/.config/opencode/agents/`, claude-code → `~/.claude/agents/`,
codex → `~/.codex/agents/`) and puts the binary on PATH; `--list` shows the
targets without changing anything, `--host auto` picks hosts whose config
directory already exists, and `--dir <dir> --host <one>` installs into a
project-local agent directory (e.g. `.claude/agents`). `--dry-run` previews
creates/updates. On Windows, download the release zip and put `w1mer.exe` on
PATH.

Core commands:

```sh
w1mer init                      # scaffold .w1mer/
w1mer next                      # reviewer / implementer / explorer for the next batch
w1mer batch-start 05            # record the boundary, gate completeness, refuse a dirty tree
w1mer show 05 --files           # committed diff summary (lockfiles hidden)
w1mer roadmap export            # regenerate ROADMAP.md from the .w1mer/tasks/ tree
w1mer lint                      # check task-side docs against their role templates
w1mer doctor                    # archive / install / roadmap health
w1mer archive                   # move closed task trees into tasks_archive/
w1mer require --min 0.5.3       # fail on a stale binary
```

The skill text itself still installs into your harness's skill directory —
e.g. `npx skills add pjh456/w1mer -a opencode -g`, or copy `w1mer/` to
`~/.agents/skills/w1mer/`. The CLI and the skill are versioned together: run
`w1mer require --min 0.5.3` (the version this skill targets) at session start.

The full surface and the optional schema keys (`gates`, `show_exclude`,
`frozen_sections`, `min_cli`) are in [`cli/README.md`](cli/README.md). The
original `w1mer/scripts/w1mer.py` is frozen as a reference implementation and
black-box parity harness — it no longer tracks newer commands; the Rust binary
is the shipped CLI.

## Why I built my own wheel

Most off-the-shelf multi-agent frameworks (GSD, orchestrator-workers, ...)
hold a "the more parallelism the better" philosophy, letting multiple
write-capable agents run concurrently.

But when I used them on a Rust project, that philosophy became a burden —
agents fought over the compiler and the test runner, CPU usage stayed pinned,
and it even shut my machine down a few times! After all that churn, little
got done and a lot of tokens went to waste!

It's clear that on compiled-language projects (Rust, C++, ...), staying
simultaneously fast, token-efficient, and smooth-running is no easy feat —
though it's not an "impossible triangle" either!

Drawing on my experience building large Rust projects, I distilled a complete
multi-agent development framework for compiled codebases: keep compilation
exclusively owned by a single writer while running read-only work in
parallel, squeezing value out of what would otherwise be idle wait time. This
makes long-running, autonomous, efficient development of compiled projects
actually possible!

## Core mechanisms

### Three-concurrent pipelined scheduling

Development is divided into multiple **main batches** and **sub batches**;
each batch is centered on completing one task.

Normally, agents run in **main batches** with three-way concurrency. Each
**main batch** runs three agents in parallel, each with a distinct duty:

```
Reviewer:    re-reviews the task completed last batch (read-only, writes a review)
Implementer: completes the current task (only writer; compiles & commits)
Explorer:    investigates the next task (read-only, writes a plan)
```

> Put it elegantly: one batch holds the "past", the "present", and the
> "future" at once XD

### Review independence & fix loop

When a **main batch** hits an abnormal condition, development enters a
**sub batch** with a single Fixer:

1. When the Reviewer finds problems, the Fixer fixes them and updates the
   review document;
2. When the Implementer is interrupted mid-way, the Fixer finishes the
   half-done work and reports.

Once fixed, development returns to the **main batch**, and the Reviewer now
reviews the Fixer's fixes.

> Depending on complexity, **sub batches** can nest inside **sub batches**
> (when the Fixer fixes wrong)

### Interrupt recovery

An agent that exits abnormally or returns empty is treated as an *unfinished
stage*, recovered per role:

1. Explorer / Reviewer: relaunch
2. Implementer: check the working tree first
   - Clean (no half-done work): relaunch the Implementer to redo the task
   - Dirty: dispatch a Fixer agent to finish the half-done work, taking on
     the Implementer's reporting duty
3. Fixer: dispatch a Fixer to resume the repair

### Persona persistence under long context compression

In practice, an AI gradually loses its role after many context compressions
and eventually the loop collapses — so a programmatic flow is needed to keep
it in check.

When using the CLI, the AI is re-prompted to manually open the corresponding
batch and cross-check the list of agents that have not joined, and the batch
must be closed manually after it ends.

This process significantly improves the main agent's persona persistence over
long-running development. In testing, role retention went from about 7
consecutive compression loops to **theoretically unlimited**.

### Permissions that survive unattended runs

Subagents cannot answer permission prompts: an `ask` rule silently stalls the
batch. The shipped host files therefore use only `allow`/`deny`:

- **Readers** (explorer / reviewer / mapper) get a broad shell but deny every
  build, test, format and git-write command, and may edit only `.w1mer/**`
  (never `STATE.json` or `.git/`).
- **Writers** (implementer / fixer) may compile and commit, but deny `git
  push`, history rewrites, `rm -rf`, `sudo`, `cargo publish/clean/install`,
  and direct state edits.
- **No nested teams**: every subagent denies spawning another subagent, which
  would otherwise break single-writer compile exclusivity.

The rules match raw command text, so they are a guard, not a sandbox; the
prompt contract and review still enforce the rest.

### Rolling hierarchical IDs

Tasks use unbounded rolling numeric IDs (`05`, `05.1`, `05.1.1`, ...). Any
node can branch deeper on demand.

For example: when the Reviewer finds follow-up problems, it appends `05.1`,
`05.1.1`, keeping cross-references stable.

Ordering is pre-order traversal (parent first, children right behind).

### A task tree with documents beside their tasks

*Instead of having AI read one ever-growing document, the task tree is the
fact source and each task carries its own plan, review and results documents.*

Since 0.5.0 `.w1mer/tasks/` is the task fact source: one directory per task
id, every level holding `task.toml` (`05.1` lives at `tasks/05/1/task.toml`).
`ROADMAP.md` and `ROADMAP_ARCHIVE.md` are read-only export views regenerated
by `w1mer roadmap export`; their table format is parsed only by the one-time
`w1mer roadmap migrate`. Task-side documents (`plan.md`, `review.md`,
`results.md`) live beside `task.toml` in the task directory, created through
`w1mer new plan|review|results --parent <task>` and checked against their
role templates by `w1mer lint`.

The older series directories are retired: `w1mer relocate --plan` and
`--apply` move them into the task tree (domain logs and ownerless docs land
in `.w1mer/docs/`), and `w1mer retitle` migrates legacy documents to the
pure-id frontmatter contract. The same archive is exposed to sub-agents as
seven tools through the `w1mer mcp` stdio server, so agents operate through
the CLI or MCP instead of hand-editing generated files.

Tasks themselves are divided into four states:

- `todo`: not yet implemented
- `done`: completed but not yet reviewed
- `reviewed`: confirmed clean by review; can stay as is
- `issue`: review found problems; waiting for the Fixer to re-implement

### Bill-friendly layered codebase docs

As a project iterates, the traditional "write codebase once, use everywhere"
approach actually adds noise.

In my view, a codebase doc should stay stable overall while its details keep
updating — this helps agents understand the current state better than sending
them back to stale docs that then force them to read even more source code.

W1MER's codebase docs use two physical layers plus an optional orientation
fast path:

- **Orientation fast path**: an optional, script-generated `ARCH_MAP.md` /
  `ORIENT.md` (a short orientation map) with the module table, dependency
  edges, entry chains and "where to change what". Agents read this before the
  long docs, so routine tasks never pay the full-docset price.
- **Stable layer**: a long-lived project map, designed to change rarely, split
  into per-module docs so an update never needs to cross documents — which
  also cuts the input/output cost and context demand of a rebuild. The
  overview docs (`STACK → STRUCTURE → CONVENTIONS`) keep a fixed order and are
  read **on demand** when a task touches toolchain, build or dependency
  direction.
- **Dynamic layer** (recent changes, field details): fully isolated from the
  stable layer, forming its own document series, also queryable quickly via
  the CLI.

Every role also follows **context discipline**: locate definitions and callers
first, read the relevant surrounding context on demand, and never bulk-read
module docs, test corpora, generated files, lockfiles or benchmark blobs. Read
in proportion to the task, so a small edit does not pay for a large refactor's
context.

In every **main batch**, the Reviewer also watches for architecture changes and
records a one-line delta with `w1mer delta -m <module> "..."`; a periodic
`w1mer sync --apply` folds those deltas into the module docs.

Architecture docs are updated periodically: increments are merged into the
stable documents and the changelog is cleared.

## Project layout

```
W1MER/
├── README.md           # this file (English)
├── install.sh          # one-line installer (Release download + SHA256)
├── cli/                # the Rust CLI (single crate; tests + release profile)
│   ├── src/            #   commands, schema, state ledger, roadmap, assets
│   └── tests/          #   end-to-end CLI tests
├── docs/
│   └── README-zh.md    # Chinese README
├── .github/workflows/  # CLI checks + cross-platform Release
└── w1mer/              # the skill package (host agents + docs + templates)
    ├── SKILL.md        #   skill entry (Anthropic Agent Skills format)
    ├── roles/          #   canonical role prompts (single source of truth)
    ├── references/     #   roles / scheduling / archive / codebase / mapping specs
    ├── templates/      #   .w1mer/ scaffold + schema.yaml registry (embedded in the binary)
    ├── scripts/        #   w1mer.py reference CLI + gen_hosts.py renderer
    ├── tests/          #   black-box suite (also used as Rust parity harness)
    └── hosts/          #   generated host agent definitions (embedded in the binary)
        ├── agents.json #     per-role metadata + OpenCode permission blocks
        ├── opencode/   #     .md agents → ~/.config/opencode/agents/
        ├── claude-code/ #    .md agents → ~/.claude/agents/
        └── codex/      #     .toml agents → ~/.codex/agents/
```

## Development

```sh
cd cli
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test                       # unit + end-to-end
cargo build --release
```

The original Python suite still runs as a black-box parity harness against the
Rust binary:

```sh
cd w1mer && W1MER_CLI=../cli/target/release/w1mer python3 -m unittest discover -s tests -v
```

Releases are produced by pushing a `v*` tag; the workflow refuses a tag that
does not match `cli/Cargo.toml` and publishes Linux (gnu + musl), macOS and
Windows archives with SHA256 checksums.

## Status

In production use, participating in long-term development and maintenance of:

- [OxideJS](https://github.com/pjh456/OxideJS/): a Rust-based JavaScript execution engine
- [pjh_cli](https://github.com/pjh456/pjh_cli/): a C++20-based cross-platform CLI toolkit

## Environment gotchas

Agent tool shells are usually **non-interactive, non-login bash**: they do not
read `~/.bashrc` or `~/.profile`. If `cargo`/`rustc` work in your terminal but
not in an agent, expose the rustup shims on the system PATH (they re-resolve
the active toolchain, so this is lossless):

```sh
for f in ~/.cargo/bin/*; do sudo ln -s "$f" /usr/local/bin/; done
```

Verify with `bash -c 'cargo --version && cargo nextest --version'` — not with
an interactive shell.

Likewise, a harness-provided scratch directory may be root-owned
(`drwxr-xr-x root root /tmp/opencode`). Either `chown` it to the user, or use
a user-owned scratch dir consistently; do not have agents and their prompt
disagree about the path.

## FAQ

### Does W1MER interfere with other skills?

W1MER only constrains a project's development conventions and does not affect
knowledge-type skills. However, combining it with skills that impose their own
orchestration flow (e.g. Oh-My-Opencode) is not recommended — that combination
is untested and unsupported, i.e. undefined behavior.
