# W1MER — Layered Codebase Docs

## Problem

A codebase documented once and never updated becomes noise: agents read stale
docs, then must dig into source to reconstruct reality. But rewriting the
whole codebase docset on every change breaks prompt-cache prefixes and burns
tokens.

Solution: the codebase docset stays **stable overall** while **details keep
updating** — two physically separated layers, and the stable layer itself
splits into a cheap global prefix + per-module docs.

## Layers

### Stable layer — `.w1mer/codebase/`

- `INDEX.md` — module registry (`module | doc | last_sync | note`); the
  `w1mer sync` tag namespace.
- Optional **orientation map** (`ARCH_MAP.md` or `ORIENT.md`, a short
  orientation map):
  crate/module table, dependency edges, entry-point chains, "where to change
  what", known co-change pairs. It is a project-generated fast path — keep a
  script (e.g. `scripts/arch_map.py`) so it can be regenerated in seconds and
  never hand-edited. Agents read it **before** the long overview docs.
- Overview docs, project-wide, cheap to refresh:
  `STACK → STRUCTURE → CONVENTIONS`. Read **on demand** — only when the task
  touches the toolchain, build profile, CI or dependency direction.
- One doc per module (`<module>.md`): responsibilities, key types, internal
  data flow, contracts, invariants.

- Module docs are read **one section at a time** (`doc` indexes / heading
  grep), never as a whole set.
- The **fixed order** of the overview docs still gives a stable prompt
  prefix when they are needed; the orientation map is the cheap first hop.
- Module docs are generated **one mapper per module** (map-reduce), so a
  mapper never reads the whole codebase.

### Dynamic layer — task directories & `.w1mer/CHANGES.md`

The volatile material lives beside the tasks it belongs to: task-side
documents in `tasks/<task>/` (`plan.md` analysis cards, `review.md` review
conclusions, `results.md` outcome logs; read via `w1mer list` / `show`,
graph in `.w1mer/doc_graph.json`), created by `w1mer new plan|review|results
--parent <task>`. The old series directories are retired by `w1mer relocate`
(domain logs and ownerless docs land in `.w1mer/docs/`). Holds everything too
volatile for the stable layer:
recent changes, field-level deep dives, concerns/known debt.

- Never inserted into the stable prefix — read on demand via the CLI.
- `CHANGES.md` (at the `.w1mer/` root since the series retirement) is the
  changelog where reviewers record architecture-impact deltas during main
  batches.

## Context discipline

- Locate definitions and callers first (`rg`, `git grep`, ctags,
  compiler/RA references, the project index) and read the relevant surrounding
  context on demand; read the hit, not the whole file.
- Never bulk-read the module-doc set, test corpora (`tests/`, fixtures),
  generated files, lockfiles or benchmark snapshots.
- Read in proportion to the task: a small edit needs only the local context, a
  large refactor may need more.

## Write throttling

- In every main batch, the Reviewer records a short **architecture-impact
  note** with `w1mer delta -m <module> "<what changed, which contracts moved>"`
  (module names from `codebase/INDEX.md`). The command owns the bullet format,
  section placement and de-duplication; never hand-edit the list.
- A periodic **compact** merges accumulated deltas into the target module
  doc, then clears the changelog.
- One cache invalidation per compact; long stable periods in between → fewer
  cache misses and less extra output.

## Compact flow

```
reviewer notes ── accumulate in CHANGES.md ── compact ──> codebase/<module>.md
                                           ^                        |
                                           └──── changelog cleared ─┘
```

A periodic compact (`w1mer sync --apply`, or reviewed by the orchestrator
first) turns the accumulated notes into module-doc updates. Delta lines are
tagged with their target module, e.g. `- [gc] contract X moved` (module
names from `codebase/INDEX.md`). Untagged lines are listed as unassigned for
manual triage. `sync --apply` appends a new `## Compact` block and preserves
all earlier blocks until a mapper or maintainer re-maps/edits the module doc;
it also refreshes the module row's `last_sync` cell in `codebase/INDEX.md`
with the current commit. When a doc drifts too far to patch, re-map that
module with one mapper (see `references/map-codebase.md`).
