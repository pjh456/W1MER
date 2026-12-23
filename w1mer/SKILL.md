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

- The orchestrator runs `w1mer batch start <task>` before launching the batch
  and `w1mer batch end <task>` after the batch's commits.
- Every sub-agent runs `w1mer batch ensure <task>` + `w1mer role join <task> <role>`
  on startup (`ensure` is idempotent — does `batch start` on the orchestrator's
  behalf if it was compacted; `role join` runs the `role_start` gate before
  recording the join and the `role_start` hook after).
- Every sub-agent's last step before returning is `w1mer role done <task> <role>`:
  it runs the `role_done` exit checklist (every command runs, all failures are
  reported together; any failure refuses the done), and only a passing
  checklist marks the role done. Done is idempotent — a repeat is a no-op.
- Roles are three-state: MISSING (never joined) / WORKING (joined, not done) /
  DONE. `status` and `brief` show the three states; `doctor` warns about
  zombie roles (joined, never done, in a closed batch).
- `batch start` gates completeness: it refuses to move on while the previous
  batch's expected roles are not all done (main: reviewer, implementer,
  explorer; sub: fixer) — a dropped implementer is exposed at the next
  boundary, the error separating `not joined` from `joined, not done`. A
  repair sub-batch (`05.1`) is exempt. A main batch may still be **finished
  by a fixer**; `role join <task> fixer` is accepted and `batch end` records
  `delivered_by: fixer` (warning, not a failure). If a main batch closes
  `delivered_by: incomplete` with no commits (`base == end`) and its task is
  still open, `batch start <task>` may retry the same id with a fresh ledger
  entry (relaunching the implementer); an incomplete batch with committed work
  still needs a fresh repair sub-id.
- Batch boundaries are also **working-tree boundaries**: `batch start` and
  `batch end` refuse a dirty tree unless `--allow-dirty`, so `end` never points
  at a commit older than the work. `batch ensure` deliberately has no such
  check — readers join while the implementer is still editing. If `schema.yaml`
  declares `gates:` / `hooks:` for the four phases (`batch_start` /
  `batch_end` / `role_start` / `role_done`), gates verify (batch boundaries
  fail fast; `role done` runs the whole checklist and aggregates failures)
  and hooks are best-effort actions that never block; `--skip-gates` is the
  emergency exit.
- `w1mer show <task>` reads the committed diff / file content at an endpoint
  from git objects, so readers never see the implementer's in-flight edits.
  `--files` lists the changed paths with add/delete counts, `--lines A:B`
  slices a file, and `schema.show_exclude` hides lockfiles and generated blobs
  from the diff by default.
- **Batch boundary ritual**: `w1mer doctor` → `w1mer re-rank` → re-prioritize
  where judgment is needed (`set task <id> --section <s>`) → `w1mer next`
  (main: reviewer / implementer / explorer table; sub: repair `target`, fresh
  ledger `batch` id and `fixer`; `resume` if a batch is still open) →
  `w1mer batch start <implementer task>` (or `<batch> --type sub`). Skipped
  open tasks are recorded with `w1mer defer <id>` — every skip is a promotion
  step, so nothing defers forever.

Full protocol in `references/scheduling.md` (Batch lifecycle).

## Task IDs

Tasks use **unbounded rolling hierarchical IDs**: `05`, `05.1`, `05.1.1`, ...
Any node can branch deeper on demand (e.g. a reviewer finding follow-up
problems appends `05.1`, `05.1.1`) without touching parent IDs — keeping
cross-references stable. Ordering is pre-order traversal (parent first,
children right behind).

## Task tree & documents

Since 0.5.0 the task fact source is the nested tree under `.w1mer/tasks/`:
each task is a directory holding `task.toml` (`05.1` lives at
`tasks/05/1/task.toml`), and `tasks/sections.txt` holds the section order.
A task-side review's verdict is the first line under `## 判定` (`pass` /
`issue` / `fail`); `w1mer doctor` derives its review state from that heading
when the file has no frontmatter `state`.
`ROADMAP.md` and `ROADMAP_ARCHIVE.md` are export views regenerated by
`w1mer roadmap export`; their table format is parsed only by the one-time
`w1mer roadmap migrate`.

Task-side documents live beside `task.toml` in the task directory:
`plan.md`, `review.md`, `results.md` (further copies use numbered slots such
as `plan-2.md`). `w1mer new plan|review|results --parent <task>` creates the
skeleton from the role template, and `w1mer lint` validates task-side docs
against it (report-only; legacy docs are listed, never rejected). The older
series directories are retired: `w1mer relocate --plan` / `--apply` moves
them into the task tree or, for domain logs and ownerless docs, into the
`.w1mer/docs/` residual; `w1mer retitle` migrates legacy docs to the pure-id
frontmatter contract.

Agents operate through the CLI (`w1mer --help` is authoritative for every
command and option) or the `w1mer mcp` server, never by hand-editing task
files, exports or generated artifacts:

```sh
w1mer init                                      # scaffold .w1mer/
w1mer new task --section <s> --title "..."      # or new plan|review|results --parent <task>
w1mer adopt <type> <path> [--all] [--dry-run]   # adopt legacy hand-written docs
w1mer set task <id> --state <state> [--effect "..."] [--section <s>]
w1mer list [--type <type>] [--all|--todo/--done/--issue/--reviewed] [--full] [--id <id>]
w1mer defer <id>                                # a task was skipped (promotion step)
w1mer re-rank                                   # re-sort the task tree by (defer desc, id asc)
w1mer roadmap trim|export|migrate               # budgets, export view (--check read-only), one-time table split
w1mer retitle [--check|--apply]                 # legacy frontmatter/filename migration
w1mer relocate --plan|--apply                   # retire series dirs into the task tree
w1mer lint [--json]                             # task-side doc templates
w1mer batch start <task> [--type main|sub] [--allow-dirty] [--skip-gates]
w1mer batch end <task> [--allow-dirty] [--skip-gates]
w1mer batch ensure <task> [--type main|sub]   # idempotent batch start (subagent startup)
w1mer role join <task> <role>                 # record liveness; role_start gate runs first
w1mer role done <task> <role> [--skip-gates]  # role_done exit checklist, then records done
w1mer show <task> [--files] [--file <p> --at base|end] [--lines A:B] [--brief]
w1mer commits <task>                            # every commit in base..end
w1mer snapshot <task> [--prune]                 # reader worktree at the end commit
w1mer cargo <args...>                           # cargo with an isolated target directory
w1mer next [--json]                             # reviewer / implementer / explorer table
w1mer status [--json]; w1mer brief              # batch state; <=200-line status card
w1mer build                                     # rebuild .w1mer/doc_graph.json
w1mer orphans [--series <type>] [--archive] [--json]
w1mer staleness [--report|--touched|--touch <doc>] [--json]
w1mer delta -m <module> "..."                   # append one architecture-impact delta
w1mer sync [--apply]                            # compact deltas into module codebase docs
w1mer doctor [--verbose] [--fix]; w1mer gate [--phase batch_start|batch_end|role_start|role_done] [--role <r>]
                                                # doctor: INFO facts don't count as warnings;
                                                # leaf-only missing-card warnings
w1mer archive [--keep-recent N] [--dry-run]     # move closed trees into tasks_archive/
w1mer artifact-init; w1mer mcp; w1mer require --min <version>
```

The type registry lives in `.w1mer/schema.yaml` (series directory, naming
pattern, state machine, optional `doc_templates:` and `series:`
dispositions). Task state lives in `task.toml`; other document types carry
YAML frontmatter with the six-field contract (`id`, `task`, `state`, `title`,
`anchors`, `verified_at`). `w1mer build` emits `.w1mer/doc_graph.json` (nodes:
tasks and documents; edges: task `doc` fields, the task tree's hierarchy,
frontmatter `task`, task-side locations and doc-to-doc mentions). Humans read
via `list`/`brief`/`show`; scripts read the graph. `w1mer orphans` finds docs
with no edge to an open task; `w1mer staleness` audits the survivors against
their `anchors`/`verified_at`.

## Layered codebase docs

Codebase docs split into two layers for provider context-cache friendliness:

- **Orientation fast path** (`.w1mer/codebase/ARCH_MAP.md` or `ORIENT.md`,
  optional, a short orientation map): module table, dependency edges, entry
  chains, "where to change what". Script-generated so it is cheap to refresh.
  Agents read this first.
- **Stable layer** (`.w1mer/codebase/`): overview docs `STACK → STRUCTURE →
  CONVENTIONS` (fixed order — a stable prompt prefix when they are needed)
  + one doc per module (`<module>.md`), read on demand, one section at a time.
- **Dynamic layer** (recent changes, field details): isolated, never inserted
  into the stable prefix; read on demand via the CLI.

Context discipline for every role: locate definitions and callers first (`rg` /
`git grep` / ctags / the project index), then read the relevant surrounding
context on demand. Never bulk-read module docs, test corpora, generated files,
lockfiles or benchmark blobs.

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
codex), shipped inside the skill. Their prompt bodies come from `roles/` and
the files are regenerated by `python3 w1mer/scripts/gen_hosts.py`; edit the
role body, never a generated host file (CI fails on drift). Install the skill
(e.g. `npx skills add <owner>/w1mer -a opencode -g` or copy this directory),
then register host agents and the CLI:

```sh
# Prebuilt binary (recommended; Linux/macOS): download + verify + install
curl -fsSL https://raw.githubusercontent.com/pjh456/W1MER/main/install.sh | sh

# Or build from source, then register agents and put the binary on PATH
cargo install --path cli --locked
w1mer install [--host opencode|claude-code|codex|all] [--link] [--bin-dir <dir>]
```

The CLI is a self-contained Rust binary: the templates and host agent
definitions above are compiled in, so `init` and `install` need no skill
directory and no Python. `w1mer/scripts/w1mer.py` is frozen as the historical
reference and parity harness; it is not a feature-complete fallback.

**Skill/binary drift**: the skill text and the binary are distributed
separately. This skill targets `w1mer >= 0.6.0`; bump this number in the same
commit that bumps `cli/Cargo.toml`. At session start run
`w1mer require --min 0.6.0`; an `unknown command` error or a failing `require`
means the installed binary is stale and must be upgraded before any
orchestration work.

`install` copies each host's agent definitions to its agent directory
(opencode → `~/.config/opencode/agents/`, claude-code → `~/.claude/agents/`,
codex → `~/.codex/agents/`) and puts the `w1mer` binary on PATH
(`--list` shows the targets without changing anything). `--host auto` picks
hosts whose config directory already exists; `--dir <dir> --host <one>`
installs into a project-local agent directory instead (e.g. `.claude/agents`),
and `--dry-run` previews creates/updates. After installing, run `w1mer doctor`
inside the project: it checks agent-copy drift, CLI/PATH resolution, unresolved
or duplicate ids, unindexed hand-written docs, the roadmap readiness backlog,
and zombie ledger entries. Codex reads agents as TOML files and picks up the
skill itself from `~/.agents/skills/` automatically.

The shipped host files use the **OpenCode V2 `permissions:` list** (ordered,
last matching rule wins). Readers deny build/test/format and git writes;
writers deny irreversible operations; no subagent may spawn another
subagent. See `references/roles.md` (Permissions).
