# W1MER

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
`w1mer require --min 0.2.0` catches a stale binary when the skill text and the
binary are upgraded separately. The original `w1mer/scripts/w1mer.py` is kept
as a reference implementation and fallback; the Python test suite doubles as a
black-box parity harness against the Rust binary (`W1MER_CLI=... python3 -m
unittest discover -s tests`).

See [`cli/README.md`](cli/README.md) for the full command surface and the
optional schema keys (`gates`, `show_exclude`, `frozen_sections`, `min_cli`).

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

### Standardized series-document handling

*Instead of having AI read one ever-growing document, split it into "one
index + many detailed documents"*

I generalized this pattern from real development, so I believe it applies to
any series of documents — performance results, review reports, implementation
outcomes, bug root causes, and more.

W1MER ships a reusable way to operate on such document series, wrapping the
create/read/update/delete of this complex yet efficient pattern into a
lightweight CLI — from creating a series, adding new entries, to rebuilding
the index.

Agents no longer need to read how to maintain this machinery one by one; they
participate directly through the CLI, staying crash-free and highly available
over the long run.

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
  `ORIENT.md` (≤120 lines) with the module table, dependency edges, entry
  chains and "where to change what". Agents read this before the long docs,
  so routine tasks never pay the full-docset price.
- **Stable layer**: a long-lived project map, designed to change rarely, split
  into per-module docs so an update never needs to cross documents — which
  also cuts the input/output cost and context demand of a rebuild. The
  overview docs (`STACK → STRUCTURE → CONVENTIONS`) keep a fixed order and are
  read **on demand** when a task touches toolchain, build or dependency
  direction.
- **Dynamic layer** (recent changes, field details): fully isolated from the
  stable layer, forming its own document series, also queryable quickly via
  the CLI.

Every role also follows a hard **read budget** (≤1200 lines per task, ≤200
lines per file, ~40 lines around a located symbol) and reports its actual
read set as a `Read:` line, so context waste is auditable.

In every **main batch**, the Reviewer also watches for architecture changes,
summarizing a brief architecture-impact note in the review document.

Architecture docs are updated periodically: increments are merged into the
stable documents and the changelog is cleared.

## Install

The skill package is self-contained — install it into your host's skill
directory (e.g. `npx skills add pjh456/w1mer -a opencode -g`, or copy the
`w1mer/` directory), then register the host agents and the CLI:

```sh
python3 <skill-dir>/scripts/w1mer.py install [--host opencode|claude-code|codex|all]
                                            [--link] [--bin-dir <dir>]
```

`install` copies each host's agent definitions into its agent directory
(opencode → `~/.config/opencode/agents/`, claude-code → `~/.claude/agents/`,
codex → `~/.codex/agents/`) and puts a `w1mer` launcher on PATH (symlink the
skill script with `--link`). `install --list` shows the target locations
without changing anything. On Windows the launcher is a `.bat` that forwards
to the skill script. Codex reads agents as TOML files and discovers the skill
itself from `~/.agents/skills/` (USER scope) automatically.

Run `w1mer doctor` inside the project after installing (and at batch
boundaries): it reports agent-copy drift, CLI/PATH resolution, unresolved or
duplicate ids, and unindexed hand-written documents, without modifying
anything.

## Project layout

```
W1MER/
├── README.md           # this file (English)
├── docs/               # READMEs
│   └── README-zh.md    # Chinese README
└── w1mer/              # the skill package (self-contained; install whole dir)
    ├── SKILL.md        #   skill entry (Anthropic Agent Skills format)
    ├── references/     #   roles / scheduling / archive / codebase / mapping specs
    ├── templates/      #   .w1mer/ scaffold + schema.yaml registry
    ├── scripts/        #   w1mer.py CLI (init/install/new/adopt/doctor/set/defer/re-rank/
    │                   #   list/build/sync, batch lifecycle batch-start/batch-end/
    │                   #   ensure/role-join/show/status)
    ├── tests/          #   stdlib regression tests (no extra dependencies)
    └── hosts/          #   host-specific agent definitions
        ├── opencode/   #     .opencode/agent/*.md (install → ~/.config/opencode/agents/)
        ├── claude-code/    #   .claude/agents/*.md
        └── codex/      #     .codex/agents/*.toml (install → ~/.codex/agents/)
```

## Development

The CLI has a stdlib-only regression suite (sequence ids, `adopt`, recovery
bookkeeping, `doctor`):

```sh
cd w1mer && python3 -m unittest discover -s tests -v
```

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
