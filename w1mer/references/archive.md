# W1MER — Document Archive

The archive is a **many-detail-files** pattern: each document type keeps its
detail files (pure-id filenames, six-field frontmatter) as the source of
truth. Humans read a series through `w1mer list` / `brief` / `show`; scripts
read `.w1mer/doc_graph.json`, the graph `w1mer build` emits. This applies to
any recurring document series — performance results, review reports,
implementation outcomes, bug root causes.

Agents interact with the archive **through the CLI**, never by hand-editing
generated files.

## CLI reference

```sh
w1mer init                       # scaffold the planning directory from templates
w1mer mcp                        # stdio MCP server (JSON-RPC 2.0): the archive as seven tools
w1mer artifact-init              # scaffold .w1mer/artifact_registry.yaml (batch-start copy rules)
w1mer install [--host opencode|claude-code|codex|all|auto] [--link] [--bin-dir DIR]
                                  [--dir DIR] [--dry-run] [--list]
                                 # copy embedded agents + put this binary on PATH
w1mer new <type> [--parent <id>] [--title "..." (max 80 chars)] [--doc "..." (task)]
                                  [--slug <text>] [--domain <d> (perf)]
                                  [--section <s> (task: section name under tasks/;
                                  template: perf/bug/feature/infra/backlog)]
                                  [--state <s>]   # default: type's first state
                                  # kinds plan / review / results are task-side
                                  # documents: they need --parent and land as
                                  # tasks/<task>/plan.md, review.md, results.md
                                  # (numbered slots for further copies)
w1mer lint [--json]               # task-side docs against their role templates;
                                  # report-only, legacy docs are listed not rejected
w1mer adopt <type> <path> [--title "..."] [--task <id>] [--slug <text>]
                                  [--domain <d>] [--state <s>]
                                  [--all] [--include-referenced]
                                  [--dry-run] [--no-build]
                                  # adopt one doc, or every unindexed doc in a dir
w1mer doctor [--verbose] [--json] [--fix] # archive/install health; --fix repairs
w1mer set <type> <id> --state <state> [--effect "..." (task rows; max 240 chars)]
                                   [--section <s> (task: move the row across
                                    sections — re-prioritization)]
                                   [--register-if-missing (task)
                                    --title "..." --doc "..." --section <s>]
                                   [--goal "..." (task: max 3 sentences)
                                    --acceptance "<criterion>" (task: repeatable,
                                    each max 40 chars)]
                                   [--no-auto-parent (task)]
w1mer batch-start <task> [--type main|sub] [--allow-dirty] [--skip-gates]
w1mer batch-end <task> [--allow-dirty] [--skip-gates]
w1mer ensure <task> [--type main|sub]        # idempotent batch-start (subagent startup)
w1mer role-join <task> <role>                # record role liveness
w1mer show <task> [--stat] [--files] [--all-files] [--file <p> --at base|end]
                                                 [--lines A:B] [--json] [--brief]
                                   # falls back to STATE_ARCHIVE.json for old tasks
                                   # --brief: 3 lines (task+title, state+first
                                   # effect sentence, base..end commit count)
w1mer commits <task> [--json]                # commits in base..end (archive-aware)
w1mer snapshot <task> [--prune]              # check the end commit into .w1mer/snapshots/<task>
w1mer cargo <args...>                        # cargo with an isolated CARGO_TARGET_DIR (reader builds)
w1mer next [--json]                          # main table, or sub target+batch id
w1mer brief                                # status card for sub-agent startup:
                                           # batch state, open tasks per section,
                                           # 10 oldest open tasks, CI push counter;
                                           # hard cap 200 lines, self-contained
w1mer status [--json]                        # current batch state + completeness
w1mer list [--type <type>] [--all|--todo/--done/--issue/--reviewed] [--json]
                                    # task default: todo+issue
                                    # series default: open entries only, --all for all
w1mer defer <task>                 # increment a task's defer counter (it was skipped)
w1mer re-rank                      # re-sort sections by (defer desc, id asc); closed rows sink
w1mer retitle [--check|--apply] [--json]
                                   # legacy-doc migration: --check lists missing frontmatter
                                   # fields, titles over 80 chars / carrying process-noise
                                   # words, and slug filenames; --apply completes the
                                   # frontmatter, renames files to pure ids, rewrites every
                                   # reference, rebuilds the graph and verifies zero loss
w1mer relocate --plan [--series <s>] [--doc <path>] [--json]
                                   # the series-retirement construction drawing: one row
                                   # per doc with current path, owning task (doc fields
                                   # first, frontmatter task second, body mentions as
                                   # fallback), target path or .w1mer/docs/ residual
w1mer relocate --apply [--series <s>] [--doc <path>] [--no-verify]
                                   # move the docs, rewrite the task doc fields and every
                                   # doc-to-doc reference, prune the emptied series dirs;
                                   # ambiguous docs are skipped unless --no-verify; no
                                   # build, no commit — the orchestrator closes the wave
w1mer roadmap trim [--check|--apply] [--json]
                                   # row-budget migration: --check counts Task cells over
                                   # 80 chars, Effect cells over 240 and whole rows over
                                   # 200 (exit 1 when any remain); --apply cuts each Task
                                   # cell to its first sentence and moves the overflow
                                   # under a 「## 任务全文（trim 迁移）」 section at the end
                                   # of the row's Doc file (a row whose Doc is missing or
                                   # unresolvable keeps its full text), cuts Effect to its
                                   # first sentence within 240 chars, rewrites the rows
                                   # atomically, rebuilds the graph and verifies every
                                   # moved text is findable in its target document
w1mer build                      # rebuild .w1mer/doc_graph.json (INDEX files retired)
w1mer orphans [--series <type>] [--archive] [--json]
                                   # structurally dead docs (no edge to an open task);
                                   # --archive packs them into .w1mer/archive/gc_<date>.tar.zst
                                   # (verified readable before deletion) and rebuilds the graph
w1mer staleness [--report|--touched|--touch <doc>] [--json]
                                   # verification lists: structural dead, anchor dead,
                                   # suspicious (anchors changed after verified_at and more
                                   # than staleness.batches batch boundaries passed; empty
                                   # verified_at counts as 未赋锚); --touched is the reviewer's
                                   # batch input; --touch stamps verified_at with the HEAD hash
w1mer delta -m <module> "..."    # append one architecture-impact delta (dedupes)
w1mer sync [--apply] [--json]   # compact deltas into per-module codebase docs
w1mer gate [--phase batch_start|batch_end]   # run project gates on demand
w1mer archive [--keep-recent N] [--dry-run]  # move closed rows and ledger entries out
w1mer require --min <version>                # fail on a stale binary
```

Projects can extend `schema.yaml` with `gates:`, `hooks:`, `show_exclude:`,
`frozen_sections:`, `min_cli:`, `doc_templates:` and per-type `recursive:`;
`new` also honors `.w1mer/templates/<type>.md` overrides so the generated
skeleton matches the project's own doc style. `doc_templates:` declares the
task-side roles (`plan` / `review` / `results`): section structure and line /
char budgets. A declared role replaces its built-in template whole (plan 60
lines, review 40, results 20); the same template drives the `new` skeleton
and the `lint` / write-path validation, and frontmatter plus `<!-- -->`
comment lines never count against the budgets. `task.toml` carries two
optional structured fields: `goal` (max 3 sentences) and `acceptance` (each
item max 40 chars), written by `set task --goal` / `--acceptance`; `body`
keeps the full text. `hooks:` declares the boundary's best-effort
actions (`batch_start` runs after the dirty check and before the artifact
copy, `batch_end` after the gates pass); a failing hook warns with its
command and exit code and never blocks the batch, and `w1mer doctor` lists
the configured hooks as an informational item.

## MCP server

`w1mer mcp` speaks MCP over stdio (JSON-RPC 2.0) and exposes the archive as
seven tools; every tool call runs the same CLI logic, so the outputs match the
commands above. `w1mer install` registers the server in each host's config
(opencode `opencode.json`, claude-code `.mcp.json`, codex `config.toml`).

| Tool | Actions / params | Wraps |
|------|------------------|-------|
| `brief` | — | `brief` (the <= 200-line card) |
| `task` | `list` / `show` / `new` / `set` / `defer` (+ `id`, `type`, `state`, `effect`, `section`, `parent`, `title`, `doc`, ...) | the task rows and `show` |
| `batch` | `start` / `end` / `ensure` / `role-join` / `status` (+ `task`, `type`, `role`, `allow_dirty`, `skip_gates`) | the batch lifecycle |
| `docs` | `new` / `adopt` / `retitle` (+ `type`, `path`, `title`, `parent`, `all`, `dry_run`, `apply`, ...) | the typed series |
| `graph` | `orphans` / `task` (+ `series`, `id`) | the orphan list and a task's connected docs |
| `snapshot` | `task`, `prune` | `snapshot` |
| `commits` | `task` | `commits --json` |

Tool-level errors travel the MCP error channel (`isError: true` with the
CLI's message); the existing CLI stays the interface for the commands with no
tool (`next`, `doctor`, `re-rank`, `archive`, `delta`, `sync`, `cargo`).

`task` files live in `.w1mer/tasks/<id segments>/task.toml`; `set task 01
--state done --effect "+22%"` updates one file directly; `set task 01 --doc
detail/x.md` fills the doc field; `set task 01 --section bug` moves a task to
another section (re-prioritization). `w1mer new detail --parent <task>` fills
an empty doc field automatically with the new card path, so the readiness
check does not need a second `set task` call. Closing the last open child
auto-closes its ancestors:
a parent becomes `reviewed` when every descendant is `reviewed`, otherwise
`done`, and the Effect cell records `子任务全部关闭，自动收尾`. The reverse
also holds: setting a child back to `todo`/`issue` reopens every closed
ancestor (`子项重新打开，父项随动恢复`), so the ledger never has a closed
parent with open descendants. Use `--no-auto-parent` (`--no-auto-close` also
works) when a parent must stay closed deliberately. With `--register-if-missing`, a missing row is
registered first (state `todo`, then the given `--state`/`--effect` applied),
so a reviewer can append a follow-up sub-id in one call. Other types are
per-entry files.

`list` shows task rows in pick order (section order → defer desc → id). The
default line is the budget form: id, state, a 60-character title, and the
defer marker only when the counter is non-zero; `--full` adds the star marker
(the next pick), the defer column on every row and untruncated titles;
`--id <id>` prints one full task (archived tasks included).
It filters tasks by state: default shows `todo` + `issue` (the active
work); `--all` shows every state the schema declares;
`--todo/--done/--issue/--reviewed` show exactly
the selected states (combinable). This keeps long task trees cheap to read.

### Adopting legacy documents

Hand-written docs (older sessions, migrations) often sit in the type
directory or a subdirectory without a canonical `id`. `w1mer adopt` assigns
the next sequence id, moves/renames the file into the type's directory,
normalizes `id/title/state` frontmatter, and rebuilds the indexes:

```sh
w1mer adopt detail .w1mer/detail/explore/231_14_design.md --task 231.14 --dry-run
w1mer adopt detail .w1mer/detail/explore/231_14_design.md --task 231.14
```

Rules:

- Only files that already match the type's canonical id shape participate in
  the sequence scan (`42`, `PERF_gc_01`, `B007`). Legacy names, dotted task
  ids and an unexpanded `{seq:02}` never occupy a number.
- `--parent` on `w1mer new` **derives** the id only for `{roadmap}` types
  (`review`). For sequence types (`detail`, `perf`, `bug`) it is stored as the
  `task:` link and the id still comes from `{seq:N}`.
- `--dry-run` prints the target id/name and changes nothing.
- `--all` walks a directory recursively and adopts every unindexed `*.md`.
  A legacy id that is already canonical for the type and still free is kept
  (so numbering survives); everything else gets the next sequence id. Files
  referenced by a task `doc` field are skipped by default, because moving
  them would break the reference — `--include-referenced` forces it. Always
  dry-run first on a large tree.
- `w1mer doctor` lists unindexed files, subdirectories with hand-written docs,
  duplicate ids and unresolved id templates, so you can adopt deliberately
  instead of mass-moving a legacy directory.

`w1mer retitle` is the migration counterpart for archives that already carry
frontmatter but predate the contract: `--check` reports the three violation
kinds (missing contract fields, titles over 80 characters or carrying
process-noise words like 侦察/定稿/探索卡, slug filenames), `--apply` repairs
all three in one all-or-nothing pass — frontmatter completion follows the
`adopt` inference rules, cold-start documents get their `anchors` extracted
from the body's `crates/...rs` references (`:line` suffixes dropped, a
backticked symbol on the same line carried along) with `verified_at` stamped
the day of the assignment, files are renamed to pure ids, every reference in
the task files (`tasks/`, `tasks_archive/`) and doc bodies is rewritten by exact
path string, and the rebuilt graph must lose no reference or the whole
migration rolls back.

`w1mer roadmap trim` is the field-budget counterpart on the task side: a
task's title keeps the conclusion sentence only (at most 80 characters) and
the overflow moves into the task's `body`; the effect is cut to its first
sentence within 240 characters. The write side enforces the same budgets: `new --title`
rejects over 80 characters and `set task --effect` rejects over 240.

Batch state (`batch-start` / `batch-end` / `ensure` / `role-join` / `show` /
`status`) lives in `.w1mer/STATE.json` — a per-task ledger of base/end commits,
role liveness, and timing. It is machine-maintained: agents only touch it
through the CLI. See `references/scheduling.md` (Batch lifecycle) for the
protocol and the completeness gate.

Cell escaping: table cells are escaped on write (`|` → `\|`, `\` → `\\`)
and unescaped on read, so titles/effects may contain `|`. Hand-editing a row
with a raw `|` in a cell breaks the row — go through the CLI.

## CLI defaults

`schema.yaml` can pre-set subcommand flags under a top-level `defaults:`
block. Precedence: **command line > `defaults:` > intrinsic default**. Example:

```yaml
defaults:
  set:
    register_if_missing: true   # `set task` auto-registers a missing row
  new:
    section: perf
```

Only defaultable flags participate (currently `new`/`set`: `section`, `state`,
`register_if_missing`). A command-line flag always wins over the default.

## Type registry

Types are declared in `.w1mer/schema.yaml` (self-contained with the archive).
Each type declares:

```yaml
types:
  review:
    dir: "review"               # relative to .w1mer/
    id: "R_{roadmap}"            # derived from parent task id; "." → "_"
    file: "{id}.md"
    index: [id, task, state, doc]   # columns of `list` and the doc graph
    states: [pending, ok, issues]
  bug:
    dir: "bug_reason"
    id: "B{seq:03}"              # auto-incrementing sequence
    file: "{id}.md"              # pure id; the title lives in frontmatter
    index: [id, title, error, module, doc]
    states: [open, fixed]
```

- `id` may reference a parent task (`{roadmap}`) for derived numbering, or a
  sequence (`{seq:03}`) for auto-increment.
- `file` names the detail file; filenames are pure ids (`<id>.md`), the title
  lives in frontmatter. A legacy `{id}_{slug}` pattern keeps working during
  migration.

## Content files & state

Each detail file carries YAML frontmatter as its source of truth. Every
series document follows a six-field contract; `anchors` and `verified_at`
may be empty, the other four always carry a value:

```yaml
---
id: R_05_1                       # series id (filename prefix)
task: 05.1                       # owning task, empty if none
state: ok                        # type state machine
title: Re-review task 05.1       # one-line conclusion-style title
anchors: crates/x/src/y.rs:sym   # code anchors (file + symbol), comma-separated
verified_at: 2026-08-14          # last verified commit or date
---
```

`w1mer set` updates only the frontmatter `state` field. `w1mer adopt`
completes the missing fields of a legacy doc: the id is derived from the
filename prefix, the task from the task `doc` field; a task that cannot
be inferred stays empty and `adopt` warns about it.

## The doc graph

`w1mer build` scans the content files and writes `.w1mer/doc_graph.json`;
the series INDEX files are retired. Nodes are tasks (the `task.toml` files
of `tasks/`) and
documents (every series entry plus the task-side `plan.md` / `review.md` /
`results.md` slot files); edges carry a `via` naming their source:

| `via` | Edge | Source |
|---|---|---|
| `roadmap_doc` | doc → task | the task's `doc` field resolves to the document |
| `task_parent` | task → task | the task tree's directory hierarchy (path prefix) |
| `frontmatter_task` | doc → task | the document's frontmatter `task` field |
| `body_ref` | doc → doc | the document's body mentions another document's path |
| `task_sidecar` | doc → task | a task-side document lives in its task's directory |

The graph also carries a `domains` view: the `results.md` slot files grouped
by their task's section — the domain log the retired `results/` series used
to keep by hand.

`tasks_archive/` trees and cold archives (tarballs) are not edge sources.
Content is the source of truth — the graph is rebuilt from it on every
`build`, never edited by hand. Closure comes from the frontmatter `state`
field: a schema-declared `closed_states` set wins, else the built-in
`done`/`reviewed`/`fixed`. `list --type <series>` mirrors the same split
(open entries by default, `--all` for everything).

The graph feeds two lifecycle commands: `w1mer orphans` finds the structurally
dead docs (no edge to an open task) and `--archive` packs them into
`.w1mer/archive/gc_<date>.tar.zst`; `w1mer staleness` audits the survivors
against their `anchors`/`verified_at` (the make model: doc = goal, anchors =
dependencies, `verified_at` = last verification), and `staleness --touched`
narrows the audit to the docs the current batch's `base..end` range touches —
the reviewer's tri-state input (still valid / declaration drifted / doc dead).

## Rolling hierarchical IDs

Tasks use **unbounded rolling numeric IDs**: `05`, `05.1`, `05.1.1`, ...
Any node branches deeper on demand (e.g. a reviewer appending follow-up
problems) without touching parent IDs.

- Ordering is pre-order traversal: parent first, children right behind.
- Comparison: split the id on `.`, compare element-wise; a shorter prefix
  sorts before its descendants.
- Sub-batch fixes are sub-ids of the task being repaired.

## Cross-references

Derived ids keep cross-references stable across review / results / bug docs:
a task `05.1` links to `R_05_1.md` and its result record. Never batch-renumber
existing ids.
