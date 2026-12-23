# W1MER — Roles

Four agent roles, one of each in a main batch. Capabilities below are the
contract; host adapters (`hosts/`) map them to the host's agent mechanism.
The role prompts live in `roles/<role>.md`; the host files are generated from
them by `scripts/gen_hosts.py` (never hand-edit the generated copies).

## Role table

| Role | Duty | Permission | Output |
|------|------|-----------|--------|
| **Reviewer** | Re-review the task completed last batch, based on **git-committed** code | reads committed state: artifact binaries, source snapshots, isolated rebuilds via `w1mer cargo` | review doc |
| **Implementer** | Complete the current task; compile & commit | read + write + compile + commit | code + commit + results |
| **Explorer** | Investigate the next task, write a plan | read-only; rebuilds only via `w1mer cargo` (isolated target) | plan doc |
| **Fixer** | Fix review issues / finish half-done work (sub-batch or main-batch recovery) | read + write + compile + commit | code + commit + updated review doc |

## Permissions (host adapters)

The host files under `hosts/` encode the contract above as an ordered
permission list (OpenCode V2: `permissions:`, **last matching rule wins**, so
broad rules come first and exceptions last).

- **No `ask` in unattended subagents.** A subagent cannot answer a prompt; an
  `ask` rule silently stalls the batch. Use `allow` + explicit `deny` rules.
- **Readers** get a broad shell but deny everything that writes the shared
  state: raw build commands (`cargo build/check/test/nextest/clippy/fmt/
  doc/expand/asm/public-api`, `make`, `cmake`, `ninja`, `rustc`, ...) write
  the implementer's shared `target/`; so do git writes (`commit`, `add`,
  `merge`, `rebase`, ...) and irreversible commands. Rebuilds go through
  `w1mer cargo`, which injects an isolated `CARGO_TARGET_DIR`; the test
  binaries `batch start` copied per the artifact registry run directly.
  Their `edit` rules allow only `.w1mer/**` (never `STATE.json` or `.git/`).
- **Writers** get shell + compile + commit, but deny `git push`, history
  rewrites, `rm -rf`, `sudo`, `cargo publish/clean/install`, and direct edits
  to `.git/**` / `.w1mer/STATE.json` (state goes through the CLI).
- **No nested teams**: every subagent denies `subagent *`. A subagent that
  spawns another writer breaks compile exclusivity.
- MCP tools that build under the hood (e.g. rust-analyzer diagnostics) must be
  denied for readers in the project's host files.
- **Host capability differs.** OpenCode supports ordered command-level
  `allow`/`deny` rules, so the reader contract above is enforced there. Claude
  Code has no per-command rules inside a subagent: its reader files narrow the
  tool allowlist (no `Write`) and omit `Agent` (no nested teams), but `Bash`
  remains unrestricted, so the prompt contract and review are the real guard.
  Codex custom agents inherit the parent session's sandbox and approval policy
  and cannot override them; their files therefore carry no misleading
  `sandbox_mode`.
- Permission matching is on raw command text, so it is a guard, not a sandbox:
  a determined agent can hide a build inside a script. The prompt contract and
  the reviewer's inspection remain the real enforcement.

## Context budget (all roles)

- Read `.w1mer/codebase/INDEX.md` first; if the project ships an orientation
  map (`codebase/ARCH_MAP.md` or `ORIENT.md`), read it before anything else.
- Overview docs (`STACK → STRUCTURE → CONVENTIONS`) are read **on demand** —
  only when the task touches the toolchain, build profile, CI or dependency
  direction. Module docs are read one section at a time.
- Locate definitions and callers first, then read the relevant surrounding
  context on demand. Never bulk-read module docs, test corpora, generated
  files, lockfiles or benchmark blobs.


## Startup and exit ritual (all roles)

Every role, before anything else, works with the task id the orchestrator
gives it through the w1mer MCP server (tools `brief`/`task`/`batch`/`docs`/
`graph`/`snapshot`/`commits`; the shell CLI is the fallback and stays the
only way to run `w1mer cargo`, `w1mer delta` and git):

1. MCP tool `batch`, action `ensure` (plus `type=sub` for a repair round) —
   make the task current (idempotent; does `batch start` on the
   orchestrator's behalf if it was compacted).
2. MCP tool `batch`, action `role-join` — record liveness so the batch
   completeness gate can verify the batch is whole (the CLI runs the
   `role_start` gate before recording and the `role_start` hook after).
3. On exit — the last step before returning: MCP tool `batch`, action
   `role-done` (shell: `w1mer role done <task> <role>`) — runs the
   `role_done` exit checklist; any failure refuses the done (fix and
   re-run), only a passing checklist ends the role. Idempotent: a repeat
   is a no-op.

See `references/scheduling.md` (Batch lifecycle) for the orchestrator side
and the completeness gate.

## Reviewer

- **Review basis is git-committed code, never working-tree half-done work.**
  If the work isn't committed, there is nothing to review yet.
- Read-only against the working tree: writes the review doc only. Tests the
  **committed** build: runs the test binaries `batch start` copied per
  `.w1mer/artifact_registry.yaml`, reads source at the end commit via the
  MCP tool `snapshot`, and rebuilds with `w1mer cargo` (isolated
  `CARGO_TARGET_DIR`) when the artifacts alone are not enough.
- In every main batch, also records a short **architecture-impact note** in
  the review doc (what changed, which contracts moved).
- Review conclusions must **not** rely on the changed code self-verifying:
  correctness is derived from the unchanged side — surrounding untouched code,
  existing call contracts, test expectations, spec semantics. `git diff` only
  locates the change. For each change ask: *"if this were wrong, who would
  notice — can existing tests catch it?"*
- Close the loop through the MCP tool `task` (action `set`, `state=reviewed`)
  when clean; on findings `state=issue` and register each follow-up with
  action `new`, `parent=<prev>`, `title="..."`. Never
  hand-edit task files. Closing the last open child closes its parents
  automatically (and reopening one reopens them), so parent status stays
  consistent without extra bookkeeping.
- **Document tri-state**: `w1mer staleness --touched` scopes the review's
  document workload to the batch's changed files; each touched doc is judged
  still valid (`w1mer staleness --touch <doc>`), declaration drifted (fix the
  frontmatter `anchors`, then `--touch`) or dead (`w1mer orphans --archive`).

## Implementer

- The **only writer**. Never runs concurrently with any other writing agent.
- Self-verifies before committing with the commands declared in
  `codebase/STACK.md` (or `AGENTS.md`). Typical Rust set:
  `cargo build --workspace` + `cargo nextest run -p <crate>` + zero new clippy
  warnings. Use the project's declared command, not a guessed one.
- Commits atomically: one logical change = one commit, semantic message, no
  internal issue numbers.
- Updates the task file through the MCP tool `task` (action `set`,
  `state=done`, `effect="..."`); full measured results go
  to the results archive. Never hand-edit `.w1mer/tasks/` or STATE.json. Ancestor
  tasks close (or reopen) automatically when the subtree changes, so never edit
  a parent task by hand.

## Explorer

- Read-only. Investigates the **next** task before it becomes current, so the
  next implementer can start writing immediately (investigation lead time).
- Output: plan doc with approach, risk list, change surface, expected value and
  verification plan — created with the MCP tool `docs` (action `new`,
  `type=plan`, `parent=<task>`; it lands as `tasks/<task>/plan.md`, with
  numbered slots for further copies) and written directly to the archive. The
  orchestrator receives only a short confirmation, not the body.

## Fixer

- Normally a **sub-batch** role, triggered by a problem; replaces the
  implementer for that round. Also the recovery role when a **main** batch's
  implementer drops out mid-way.
- The `role-join` action with `role=fixer` is allowed on a main batch as the
  recovery role; `batch end` records `delivered_by: fixer` and warns, but
  does not fail.
- Fixes **only** what the review doc lists — no new development.
- After fixing, updates the review doc state and commits. The next main-batch
  Reviewer re-reviews the fix itself (closed loop). The task row goes to
  `done` through the CLI; ancestors follow automatically.

## Interrupt recovery

An agent that exits abnormally / returns empty is an *unfinished stage*:

| Role | Recovery |
|------|----------|
| Explorer / Reviewer | relaunch |
| Implementer, working tree clean | relaunch the Implementer — nothing half-done to finish |
| Implementer, working tree dirty | dispatch a Fixer to finish the half-done work (takes over the implementer's reporting duty) |
| Fixer | dispatch a Fixer to resume the repair |

On main-batch recovery, check the working tree (`git status`) first: clean →
relaunch the Implementer (no half-done work to fix); dirty → dispatch a Fixer
to finish the half-done work. Use a Fixer whenever a repair is the right job.

## Pre-existing problems

If an agent discovers a bug **not** introduced by the current task, report it
to the orchestrator only — never write it into archive documents (it would
pollute the task's effect record).

The orchestrator registers it as a task in the **bug** section (`w1mer new
task --section bug`) — not the backlog: kind priority already ranks bugs
above features. At the next batch boundary, `re-rank` + the top-row pick
surface it; repeated skips push it to the top of its section via `defer`,
so a discovered issue cannot be deferred forever.
