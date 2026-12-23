# W1MER — Scheduling

## Batch model

Development proceeds in **main batches** (normal three-way concurrency) and
**sub batches** (single-fixer repair rounds). A batch is centered on
completing one task.

### Main batch

Three agents run in parallel, one per role, each at a different pipeline
stage:

```
Reviewer     re-reviews the task completed last batch   (read-only)
Implementer  completes the current task                 (only writer)
Explorer     investigates the next task                 (read-only)
```

- **Single-writer exclusivity**: the implementer is the only agent that
  commits and the owner of the shared `target/`. Readers do not build into
  it: they test the binaries `batch start` copied per the artifact registry,
  read source at the end commit via `w1mer snapshot`, and rebuild only
  through `w1mer cargo` (isolated `CARGO_TARGET_DIR`).
- The reviewer's re-review targets the **previously committed** task, not the
  current implementer's work-in-progress.
- The explorer is read-only (rebuilds only through `w1mer cargo`), so it can
  share the batch with the implementer freely.

### Sub batch

Entered when a main batch hits an abnormal condition. A single **Fixer**
replaces the implementer:

1. Reviewer found issues → Fixer fixes them and updates the review doc.
2. Implementer interrupted mid-way → Fixer finishes the half-done work and
   reports.

Once fixed, development returns to the main batch; the next Reviewer
re-reviews the Fixer's committed fixes. Depending on complexity, sub batches
can nest inside sub batches (e.g. when a fix introduces a new problem).

## Batch lifecycle (state protocol)

Batch boundaries live in `.w1mer/STATE.json` (commits, role liveness, timing),
maintained by the CLI — not by the orchestrator's memory. This is what keeps
the protocol intact when the orchestrator is compacted mid-run.

Sub-agents work through the w1mer MCP server (tools `brief`, `task`, `batch`,
`docs`, `snapshot`, `commits`); the orchestrator keeps the shell CLI for the
scheduling commands that have no MCP tool (`next`, `doctor`, `re-rank`,
`archive`).

**Orchestrator** (main agent):

- Before launching a batch: `w1mer batch start <task> [--type sub]` — records
  the base commit, closes the previous task, and gates completeness (below).
  It also refuses a dirty source tree and runs `schema.gates.batch_start`, so
  a boundary never crosses half-committed work. `--allow-dirty` /
  `--skip-gates` exist only for interrupted-batch recovery.
- After the batch's commits: `w1mer batch end <task>` (or let the next
  `batch start` close it). `batch end` runs `schema.gates.batch_end` first and
  refuses to record `end` while the source tree is dirty.
- `w1mer next [--json]` prints the whole scheduling decision: `resume` when a
  batch is still open; `sub` when any open leaf is in `issue` — it prints the
  repair `target`, a fresh ledger `batch` id (`01.1`, `01.2`, ...) and the
  `fixer`, with reviewer / implementer / explorer explicitly null; otherwise
  `main` with reviewer / implementer / explorer ids, section, defer count and
  whether a plan doc exists.
- `batch start` refuses to reopen a closed id or to change an existing task's
  recorded batch type. A repair always gets a fresh sub-id from `next`;
  `batch ensure` keeps the recorded type and warns if the caller asked for
  another. **Empty incomplete retry**: a closed main batch recorded
  `delivered_by: incomplete` with no commits (`base == end`), whose task is
  still open in the task tree, may be restarted under the same id with
  `w1mer batch start <task>`. The ledger entry is reset (fresh base, no role
  joins, cleared delivery markers) so the relaunched implementer redoes the
  task. An incomplete batch with committed work (`base != end`), a completed
  batch, a different batch type, or a closed task still keeps the refusal and
  must go through a fresh repair sub-batch.
- `w1mer status` when in doubt about where the batch is.

**Sub-agents** (reviewer / implementer / explorer / fixer):

- On startup: call the MCP tool `batch` with action `ensure` (plus
  `type=sub` for a repair round), then action `role-join` (the CLI runs the
  `role_start` gate before recording the join and the `role_start` hook
  after). `ensure` is idempotent — a no-op if the orchestrator already ran
  `batch start`; if the orchestrator was compacted and never ran it, the
  sub-agent does it on its behalf. Without an MCP server the shell
  equivalents are `w1mer batch ensure <task> [--type sub]` and
  `w1mer role join <task> <role>`.
- On exit — the last step before returning: MCP tool `batch` with action
  `role-done` (shell: `w1mer role done <task> <role> [--skip-gates]`). It
  runs the `role_done` exit checklist: every command runs and all failures
  are reported together, and any failure refuses the done — fix the problem
  and run it again; only a passing checklist ends the role's batch. The
  registration is idempotent (a repeat is a no-op).

Roles are three-state in the ledger: MISSING (never joined) / WORKING
(joined, not done) / DONE. `status` and `brief` show the three states, and
`doctor` warns about zombie roles — joined, never done, in a closed batch.

**Completeness gate**: `batch start` refuses to move on while the previous
batch's expected roles are not all **done** (main: reviewer, implementer,
explorer; sub: fixer) — a role that joined but never ran `role done` still
blocks. This is what makes a dropped implementer *visible*: the next
`batch start` blocks with `INCOMPLETE (not joined: ...; joined, not done:
...)`, the two categories telling you whether the role never showed up or
never finished. The way past an incomplete task with committed work is a
repair sub-batch on its sub-id (`05` → `05.1`), which the gate allows; an
empty incomplete main batch with no commits can instead be retried under the
same id when its task is still open (see the empty incomplete retry above).

**Recovery is legal.** A main batch may be finished by a **fixer** after its
implementer drops out. The CLI accepts `role join <task> fixer` on a main
batch, and `batch end` **records what happened without blocking** (the
verdict is done-based — a role that only joined counts as missing):

- fixer joined, main roles not all done → `delivered_by: fixer`,
  `missing_roles: [...]`, plus a warning on stderr;
- fixer joined, all main roles done → `also_joined: fixer`;
- no fixer, main roles not all done → `delivered_by: incomplete` + warning.

`w1mer status` shows `delivered_by`, so the ledger never hides a
fixer-delivered main batch. Only the *next* `batch start` gate blocks;
closing a batch never does.

**Reading committed work**: the MCP tool `task` with action `show` prints the
cumulative diff `base..end` (planning dir excluded); `file=<path>` with
`at=base|end` reads a file at an endpoint. The Reviewer reads `end`; the
Explorer reads `base`. Both read git objects, never the working tree — so
the implementer's in-flight edits are invisible to them.
The MCP tool `snapshot` checks the end commit out into
`.w1mer/snapshots/<task>` — the reviewer's stable source tree for
whole-file reading; `prune=true` clears closed tasks' worktrees.

**Document tri-state (reviewer)**: `w1mer staleness --touched` lists the docs
the batch's `base..end` range touches (changed files ∩ doc anchors); each
touched doc gets one of three verdicts — still valid (`w1mer staleness
--touch <doc>` stamps the current HEAD), declaration drifted (fix the
frontmatter `anchors`, then `--touch`), doc dead (`w1mer orphans --archive`
packs it). Docs outside the touched set cost nothing — skip them.

**Batch boundary ritual** (after `batch end`, before the next
`batch start`):

0. `w1mer doctor` — archive/install health: unresolved or duplicate ids,
   unindexed hand-written docs, stale agent copies, roadmap readiness
   backlog, zombie ledger entries and zombie roles (joined, never done).
   Fix warnings that matter; legacy docs can be adopted one by one
   (`--verbose` lists every finding).
1. `w1mer re-rank` — deterministic: re-sorts each section by (defer desc,
   id asc); closed rows sink with defer reset.
2. Re-prioritize where judgment is needed: `w1mer set task <id> --section
   <s>` (backlog graduation, kind correction).
3. `w1mer next` — read the decision table (or `resume`). In `main` mode use
   the implementer id for `batch start`; in `sub` mode pass the printed
   `batch` id to `batch start <batch> --type sub`. Use its ids verbatim
   instead of re-deriving them.
4. If the orchestrator skips an open task, record it:
   `w1mer defer <id>` — every skip is a promotion step at the next
   `re-rank`, so a task cannot be deferred forever.
5. `w1mer archive` occasionally (e.g. when `doctor` reports a large ledger or
   a long closed tail) — keeps `tasks/`/`STATE.json` small. Ids are never
   reused: the next-id scan reads the archive too.

## Artifact registry (project init protocol)

`w1mer artifact-init` scaffolds `.w1mer/artifact_registry.yaml`: a list of
copy rules (`src` glob relative to the project root, file filter —
`executable_only` or `include`/`exclude` patterns — `dest`, `on_empty`).
`batch start` — and `batch ensure` for a task that never had one — evaluates
them synchronously and copies the matches into the destination (default
`/tmp/w1mer-artifacts`), replacing the previous generation, so readers can
test the committed build directly without building into the implementer's
shared `target/`. The copy is idempotent per batch: the ledger records the
base commit it was made for, so re-entering a batch never copies twice.

Filling the registry in is protocol work, not CLI work: at project init the
orchestrator dispatches one sub-agent to inspect the build stack (which
binaries the readers need — test binaries, bench binaries, ...) and write the
rules. The CLI only templates (`artifact-init`), validates (`doctor`) and
copies (`batch start`).

## Interrupt recovery

An agent that exits abnormally / returns empty is treated as an *unfinished
stage* and recovered by role:

| Role | Recovery |
|------|----------|
| Explorer / Reviewer | relaunch |
| Implementer, working tree clean | relaunch the Implementer — nothing half-done to finish |
| Implementer, working tree dirty | dispatch a Fixer to finish the half-done work, taking over the implementer's reporting duty |
| Fixer | dispatch a Fixer to resume the repair — the pending repair duty is still a Fixer's job |

On main-batch recovery, first check the working tree (`git status`): clean
means the interrupted Implementer left no half-done work, so a fresh
Implementer simply redoes the task; dirty means half-done work exists, so a
Fixer finishes it. When a Fixer is the right tool (dirty tree, or a sub-batch
repair), keep using a Fixer.

The ledger gives the same signal programmatically: a role that joined but
never ran `role done` is WORKING, and the next `batch start` refuses to move
on with `joined, not done` until the work is recovered — relaunch, or a
repair sub-batch when half-done work exists.

## Context discipline

- Every role reads `.w1mer/codebase/INDEX.md` first; an optional
  `codebase/ARCH_MAP.md` / `ORIENT.md` (a short orientation map) comes before
  the long overview docs. `STACK → STRUCTURE → CONVENTIONS` are on-demand, not
  a mandatory prefix: read them only when the task touches toolchain, build,
  CI or dependency direction.
- Context discipline: locate definitions and callers first, read the relevant
  surrounding context on demand, and never bulk-read module docs, test corpora,
  generated files, lockfiles or benchmark blobs. Read in proportion to the task.
- The orchestrator receives **compressed conclusions only** from sub-agents:
  changed-file list (one line each), verification result, commit hash +
  message, and leftover risks.
- Sub-agents write full content directly to archive documents; the
  orchestrator gets a "written to <doc>" confirmation.

## Output format

Each sub-agent reports:

```
Files changed:   <path> — <one line what changed>
Verification:    <tests passed / bench before→after>
Commit:          <hash> <message>
Risks left:      <none | ...>
Pre-existing:    <bugs found not caused by this task, orchestrator-only>
```
