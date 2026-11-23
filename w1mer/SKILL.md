---
name: w1mer
description: >-
  W1MER (Only one Writer, Many Explorers Read) orchestration paradigm for
  long-running autonomous agent teams on compiled codebases. Use when running
  multiple agents on a Rust/C++/compiled project — schedules main batches
  (reviewer + implementer + explorer), single-writer compile exclusivity,
  sub-batch fixer loops, rolling hierarchical task IDs, and a metadata-driven
  document archive CLI. Triggers: "w1mer", "main batch", "single writer",
  "multi-agent scheduling", "orchestrate agents", "compile exclusivity",
  "map codebase", "parallel mappers".
---

# W1MER — Only one Writer, Many Explorers Read

An orchestration paradigm for long-running autonomous agent teams working on
a shared codebase, built for **compiled languages** (Rust, C++, ...) where
the compiler is a shared, exclusive bottleneck.

Two hard constraints drive everything:

- **One writer at a time.** A single implementer owns compilation and commits
  (compile exclusivity). No two agents build or write code concurrently.
- **Many readers in parallel.** Explorers and reviewers are read-only and run
  in parallel batches — investigation and review never wait for the compiler.

## When to use

- Running multiple agents on a **compiled** project.
- You want autonomous long-running development (YOLO mode) without agents
  fighting over the compiler.
- You need cheap, token-efficient coordination documents.

## Roles

| Role | Duty | Reads | Writes |
|------|------|-------|--------|
| **Reviewer** | Re-reviews the task completed last batch, based on **git-committed** code (never working-tree half-done work) | code, git history | review docs |
| **Implementer** | Completes the current task; compiles & commits | code, plans | code, commits |
| **Explorer** | Investigates the next task (read-only, writes a plan) | code, docs | plan docs |
| **Fixer** | Fixes issues from review / finishes half-done work (sub-batch only) | code, review docs | code, commits |

## Scheduling loop

**Main batch** (normal operation) — three agents in parallel, each at a
different pipeline stage:

```
Reviewer     re-reviews last batch's committed task   (read-only)
Implementer  completes the current task               (only writer)
Explorer     investigates the next task               (read-only)
```

**Sub batch** (on problems) — a single Fixer replaces the implementer:

1. Reviewer found issues → Fixer fixes them, updates the review doc.
2. Implementer interrupted mid-way → Fixer finishes the half-done work.
3. Return to main batch; the next Reviewer reviews the Fixer's committed fixes.
4. Sub batches can nest when a fix introduces a new problem.

**Interrupt recovery** — an agent that exits abnormally / returns empty is an
*unfinished stage*:

- Explorer / Reviewer → relaunch.
- Implementer, working tree clean (`git status` shows no half-done work) →
  relaunch the Implementer to redo the task.
- Implementer, working tree dirty / Fixer → dispatch a Fixer to finish the
  half-done work (a repair job stays a Fixer's job).

**Batch lifecycle** — batch boundaries are recorded in `.w1mer/STATE.json` by
the CLI, not by the orchestrator's memory (this is what keeps the protocol
intact when the orchestrator is compacted):

- The orchestrator runs `w1mer batch-start <task>` before launching the batch
  and `w1mer batch-end <task>` after the batch's commits.
- Every sub-agent runs `w1mer ensure <task>` + `w1mer role-join <task> <role>`
  on startup (idempotent — does `batch-start` on the orchestrator's behalf if
  it was compacted).
- `batch-start` gates completeness: it refuses to leave a task whose expected
  roles did not join — a dropped implementer is exposed at the next boundary.
  A main batch may still be **finished by a fixer**; `role-join <task> fixer`
  is accepted and `batch-end` records `delivered_by: fixer` (warning, not a
  failure).
- `w1mer show <task>` reads the committed diff / file content at an endpoint
  from git objects, so readers never see the implementer's in-flight edits.
- **Batch boundary ritual**: `w1mer doctor` → `w1mer re-rank` → re-prioritize
  where judgment is needed (`set task <id> --section <s>`) → pick the `*` row
  from `w1mer list`; skipped open tasks are recorded with `w1mer defer <id>` —
  every skip is a promotion step, so nothing defers forever.

Full protocol in `references/scheduling.md` (Batch lifecycle).

## Task IDs

Tasks use **unbounded rolling hierarchical IDs**: `05`, `05.1`, `05.1.1`, ...
Any node can branch deeper on demand (e.g. a reviewer finding follow-up
problems appends `05.1`, `05.1.1`) without touching parent IDs — keeping
cross-references stable. Ordering is pre-order traversal (parent first,
children right behind).

## Document archive

Planning documents use a **single-index + many-detail-files** pattern,
managed by a lightweight CLI (`w1mer`). Agents operate through the CLI, never
by hand-editing indexes:

```sh
w1mer init                    # scaffold the planning directory
w1mer new <type> [--parent <id>] [--title "..."]   # create an entry
w1mer adopt <type> <path> [--task <id>] [--dry-run] # adopt a hand-written doc
w1mer doctor                  # read-only archive/install health check
w1mer set <type> <id> --state <state>              # update state
w1mer batch-start <task>     # record batch boundary (STATE.json)
w1mer show <task>            # committed diff / file at an endpoint
w1mer list [--type <type>] [--all|--todo/--done/--issue/--reviewed]
                                       # task default: todo+issue
w1mer defer <task>                # a task was skipped (promotion step)
w1mer re-rank                     # re-sort sections by (defer desc, id asc)
w1mer build                                        # regenerate all INDEX files
w1mer sync [--apply]                               # compact deltas into per-module codebase docs
```

The type registry lives in `.w1mer/schema.yaml` (directory, file-naming pattern,
state machine). An optional `defaults:` block pre-sets subcommand flags
(command line always wins). States live in YAML frontmatter of content files —
content is the source of truth; INDEX files are build artifacts (single-direction
sync).

## Layered codebase docs

Codebase docs split into two layers for provider context-cache friendliness:

- **Orientation fast path** (`.w1mer/codebase/ARCH_MAP.md` or `ORIENT.md`,
  optional, ≤120 lines): module table, dependency edges, entry chains,
  "where to change what". Script-generated so it is cheap to refresh. Agents
  read this first.
- **Stable layer** (`.w1mer/codebase/`): overview docs `STACK → STRUCTURE →
  CONVENTIONS` (fixed order — a stable prompt prefix when they are needed)
  + one doc per module (`<module>.md`), read on demand, one section at a time.
- **Dynamic layer** (recent changes, field details): isolated, never inserted
  into the stable prefix; read on demand via the CLI.

Context budget for every role: ≤1200 lines per task, ≤200 lines per file,
~40 lines around a located symbol; report the actual read set as a `Read:`
line.

Writes are throttled: the Reviewer records a short architecture-impact note
in its review doc; a periodic **compact** merges deltas into the target
module doc and clears the changelog.

## Map codebase

Initialize or refresh `.w1mer/codebase/` with a **map-reduce flow**: the
orchestrator does the cheap global scan (overview docs + module registry),
then spawns **one read-only mapper per module** (parallel) — each reads only
its module, writes `codebase/<module>.md`, and returns a short contract
report; the orchestrator assembles the cross-module flow in `STRUCTURE.md`
from the reports. No mapper ever reads the whole codebase.

Run after `w1mer init` and after major refactors (re-map affected modules
only). Full spec in `references/map-codebase.md`.

## Details

Full operating specs live in `references/` — read them before your first
orchestration, then as needed:

- `references/roles.md` — role capabilities, validation, commit discipline.
- `references/scheduling.md` — batch lifecycle, interrupt recovery, context.
- `references/archive.md` — CLI reference, type registry, ID rules.
- `references/codebase.md` — layered docs, compact flow, cache strategy.
- `references/map-codebase.md` — map-reduce per-module mapping.

Host-specific agent definitions live in `hosts/` (opencode, claude-code,
codex), shipped inside the skill. Install the skill (e.g. `npx skills add
<owner>/w1mer -a opencode -g` or copy this directory), then register host
agents and the CLI:

```sh
python3 <skill-dir>/scripts/w1mer.py install [--host opencode|claude-code|codex|all]
                                            [--link] [--bin-dir <dir>]
```

`install` copies each host's agent definitions to its agent directory
(opencode → `~/.config/opencode/agents/`, claude-code → `~/.claude/agents/`,
codex → `~/.codex/agents/`) and puts a `w1mer` launcher on PATH (symlink the
skill script with `--link`). `install --list` prints the target locations
without changing anything. After installing, run `w1mer doctor` inside the
project: it checks agent-copy drift, CLI/PATH resolution, unresolved or
duplicate ids, and unindexed hand-written docs. Codex reads agents as TOML
files and picks up the skill itself from `~/.agents/skills/` automatically.

The shipped host files use the **OpenCode V2 `permissions:` list** (ordered,
last matching rule wins). Readers deny build/test/format and git writes;
writers deny irreversible operations; no subagent may spawn another
subagent. See `references/roles.md` (Permissions).
