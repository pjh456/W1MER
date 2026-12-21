# w1mer CLI (Rust)

Single-binary replacement for `w1mer/scripts/w1mer.py`. Templates and host agent
definitions are compiled into the binary, so a downloaded release needs no
skill directory and no Python.

## Install

Prebuilt binaries are attached to every `v*` tag
(`x86_64`/`aarch64` Linux, `x86_64`/`aarch64` macOS, `x86_64` Windows):

```sh
# Linux / macOS: detects the platform, verifies SHA256, installs to ~/.local/bin
curl -fsSL https://raw.githubusercontent.com/pjh456/W1MER/main/install.sh | sh

# or grab a specific asset by hand
curl -fsSL https://github.com/pjh456/W1MER/releases/download/v0.3.0/w1mer-v0.3.0-x86_64-unknown-linux-gnu.tar.gz | tar -xz
sudo install -m755 w1mer-v0.3.0-x86_64-unknown-linux-gnu/w1mer /usr/local/bin/
```

Windows: download `w1mer-v0.3.0-x86_64-pc-windows-msvc.zip` and put
`w1mer.exe` on `PATH` (the shell installer is POSIX-only).

Or build from source:

```sh
cargo install --path cli --locked
w1mer install --host all          # copy embedded agents + put this binary on PATH
w1mer install --host auto --dry-run   # only hosts already configured; preview
w1mer install --host claude-code --dir .claude/agents --no-cli  # project scope
```

## Commands

```
init | install | doctor | build | orphans | staleness | sync | archive | artifact-init | mcp
new | adopt | set | list | defer | re-rank | retitle
batch-start | batch-end | ensure | role-join | status | next | brief
show | commits | snapshot | cargo | gate | require
roadmap trim
```

Everything the Python CLI did, plus:

| Command | Why |
|---|---|
| `next [--json]` | Prints the scheduling decision. `resume` if a batch is open; `sub` with a repair target plus a fresh ledger `batch` id and fixer when an issue leaf exists (reviewer/implementer/explorer null); otherwise the main reviewer / implementer / explorer table. Removes the scheduling arithmetic an orchestrator gets wrong after compaction. |
| `brief` | Hard-budget (<= 200 lines) status card for sub-agent startup: current batch state, open-task counts per section, the 10 oldest open tasks, and the CI push counter when `.w1mer/ci_push_state.json` exists. Self-contained, so it replaces reading ROADMAP + HANDOFF + STATE together. |
| `mcp` | Stdio MCP server (JSON-RPC 2.0) exposing the archive as seven tools (table below); every tool call runs the same CLI logic. `install` registers it in each host's config. |
| `batch-start` / `batch-end` dirty guard | Refuses to cross a batch boundary with uncommitted source changes unless `--allow-dirty`. `ensure` stays clean-tree-free because readers join while the implementer is editing. |
| `artifact-init` + batch-start copy | Scaffolds `.w1mer/artifact_registry.yaml`: copy rules (`src` glob, file filter, `dest`, `on_empty`) that `batch-start` evaluates synchronously to stage the committed build's artifacts (test binaries, ...) for the readers. One generation per destination; `ensure` re-entry never re-copies (the ledger records the base commit). `doctor` validates the parse; unknown keys warn, never block. |
| `snapshot <task> [--prune]` | Checks the task's end commit out into `.w1mer/snapshots/<task>` (a git worktree) — the reader's stable source tree. Idempotent while the commit matches; `--prune` removes closed tasks' worktrees. |
| `cargo <args>` | Runs cargo with an isolated `CARGO_TARGET_DIR` (`/tmp/w1mer-reader-target` unless the caller set one), so a reader's rebuild never interleaves with the implementer's shared `target/`. |
| `gate` + `schema.gates` | `batch-start`/`batch-end` run project-declared gates (`check_docs.sh`, `check_roadmap.py`, ...) and refuse to close on failure. `--skip-gates` for emergencies. |
| `show --files / --all-files / --lines / show_exclude` | Protects the reviewer's read budget: lists changed paths, hides lockfiles/generated blobs by default (`--all-files` to see them), and slices a file to `A:B`. |
| `show --brief` | Three-line batch summary: task + title, state + the first Effect sentence (cut at 120 characters), and the `base..end` commit count. The skim form of `show` for reviewers going through many tasks. |
| `commits` | Lists every commit in `base..end`, including hook-generated ones. |
| `delta -m <module> "..."` | Appends one architecture-impact delta to `CHANGES.md` with the correct bullet format, placement and de-duplication. |
| `set task` ancestor sync | Closing the last open child closes its ancestors (`reviewed` if the whole subtree is reviewed, else `done`); reopening a child reopens closed ancestors. Effect cells get a one-line note. `--no-auto-parent` disables it. |
| `adopt --all <dir>` | Adopts every unindexed `*.md` under a directory; keeps free canonical ids, skips files referenced by ROADMAP `Doc` cells unless `--include-referenced`. |
| `archive` | Moves closed task trees to `ROADMAP_ARCHIVE.md` and old ledger entries to `STATE_ARCHIVE.json`. Ids stay monotonic (the next-id scan reads the archive). |
| `require --min X.Y.Z` | Skill/binary drift guard: a stale binary fails loudly instead of silently missing a subcommand. |
| `doctor --verbose` | Default output aggregates the readiness backlog; `--verbose` lists every id. |
| `list/show/commits --json` | Machine-readable views for orchestrators, editor plugins and CI. `list` returns tasks + typed entries; `show --files` returns add/delete counts; `commits` returns hash/subject. |
| `list --full / --id <id>` | Read-budget guard for long ROADMAPs: the default task line is `id state <60-char title>`, with the defer marker appended only for a non-zero counter; `--full` restores the old view (star marker, defer column on every row, untruncated titles); `--id <id>` prints one full row (title, doc, state, defer, effect), archived rows included. `--json` and the state filters are unchanged. |
| `build` doc graph | Rewrites `.w1mer/doc_graph.json`: nodes are tasks and documents, edges come from ROADMAP `Doc` cells (`roadmap_doc`), frontmatter `task` (`frontmatter_task`) and doc-to-doc mentions (`body_ref`). The series INDEX files are retired — humans read via `list`/`brief`/`show`, scripts read the graph. `list --type <series>` keeps the open/closed split: open entries by default, `--all` for everything. |
| `orphans [--series <type>] [--archive] [--json]` | Lists structurally dead documents: no edge from the doc to an open task (liveness propagates through `body_ref` edges, so a doc mentioned by a live doc survives). `--archive` packs them into `.w1mer/archive/gc_<date>.tar.zst` — verified readable before anything is deleted — removes them from the hot tree and rebuilds the graph. |
| `staleness [--report\|--touched\|--touch <doc>] [--json]` | The verification lists against the make model (doc = goal, anchors = dependencies, `verified_at` = last verification): structural dead (the `orphans` verdict), anchor dead (anchor file gone or symbol no longer in the file), suspicious (anchors changed after `verified_at` and more than `staleness.batches` batch boundaries passed; docs with an empty `verified_at` count as 未赋锚 instead). `--touched` narrows to the docs the batch's `base..end` range touches — the reviewer's input; `--touch <doc>` stamps `verified_at` with the current HEAD short hash and commits the archive. |
| `retitle [--check\|--apply] [--json]` | Migrates legacy series documents into the contract: `--check` lists missing frontmatter fields, titles over 80 characters or carrying process-noise words, and slug filenames (exit 1 when any remain); `--apply` completes the frontmatter (id/task/state by the `adopt` rules, title from the slug when missing, `anchors` cold-started from the body's `crates/...rs` references), renames files to pure ids, rewrites every ROADMAP/ROADMAP_ARCHIVE/doc-body reference by exact path string, rebuilds the graph and verifies zero reference loss — any loss rolls the whole migration back. |
| `roadmap trim [--check\|--apply] [--json]` | Row-budget migration: `--check` counts Task cells over 80 characters, Effect cells over 240 and whole rows over 200 characters (exit 1 when any remain); `--apply` cuts each Task cell to its first sentence and moves the overflow under a `## 任务全文（trim 迁移）` section at the end of the document the row's Doc cell points at (a row whose Doc is missing or unresolvable keeps its full text), cuts Effect to its first sentence within 240 characters, rewrites the rows atomically, rebuilds the graph and verifies every moved text is findable in its target document. |

### MCP server tools

`w1mer mcp` serves these tools over stdio (JSON-RPC 2.0); tool errors travel
the MCP error channel, and the CLI stays the interface for commands with no
tool (`next`, `doctor`, `re-rank`, `archive`, `delta`, `sync`, `cargo`).

| Tool | Actions / params | Wraps |
|------|------------------|-------|
| `brief` | — | `brief` (the <= 200-line card) |
| `task` | `list` / `show` / `new` / `set` / `defer` (+ `id`, `type`, `state`, `effect`, `section`, `parent`, `title`, `doc`, ...) | the task rows and `show` |
| `batch` | `start` / `end` / `ensure` / `role-join` / `status` (+ `task`, `type`, `role`, `allow_dirty`, `skip_gates`) | the batch lifecycle |
| `docs` | `new` / `adopt` / `retitle` (+ `type`, `path`, `title`, `parent`, `all`, `dry_run`, `apply`, ...) | the typed series |
| `graph` | `orphans` / `task` (+ `series`, `id`) | the orphan list and a task's connected docs |
| `snapshot` | `task`, `prune` | `snapshot` |
| `commits` | `task` | `commits --json` |

### Optional schema keys

```yaml
min_cli: "0.3.0"            # doctor errors on an older binary
gates:
  batch_start: ["bash scripts/check_docs.sh"]
  batch_end:
    - "bash scripts/check_docs.sh"
    - "python3 .w1mer/scripts/check_roadmap.py --quiet"
hooks:
  batch_start: ["bash .w1mer/scripts/prune_debug.sh"]   # best-effort actions
  batch_end: []
show_exclude: ["Cargo.lock", "*.lock", "benchmark_baseline.json"]
frozen_sections: [isolation, api]   # list/next skip them unless --include-frozen
lang: zh                    # Chinese doc skeletons for `new`
staleness:
  batches: 3                # suspicious-list threshold in batch boundaries
```

`hooks` are the boundary's best-effort actions (unlike `gates`, a failing
hook warns and never blocks): `batch_start` runs after the dirty check and
before the artifact copy, `batch_end` runs after the gates pass. Commands go
through `sh -c` in the project root; `w1mer doctor` lists the configured
hooks as an informational item.

Per-type `recursive: true` scans subdirectories (e.g. a legacy
`detail/explore/` tree); `open_states` / `closed_states` override which task
states the scheduler and `archive` treat as open/closed. Project doc skeletons
override the built-ins via `.w1mer/templates/<type>.md`.

## Migration from the Python CLI

The on-disk formats are unchanged, so the two binaries can share an archive.
Byte-level parity is enforced by running the original Python test suite
against the Rust binary:

```sh
cd w1mer && W1MER_CLI=../cli/target/release/w1mer python3 -m unittest discover -s tests -v
```

Verified against a real 985-row roadmap / 358-entry ledger: `list`, `status`,
`re-rank` (byte-identical `ROADMAP.md`), `new`, `set`, `defer` all produce
identical output. Intentional differences:

- `build` writes `.w1mer/doc_graph.json` instead of regenerating INDEX files
  (the INDEX retirement), and `new`/`adopt` use pure-id filenames with the
  six-field frontmatter contract.

- `sync --apply` actually clears the delta list (the Python regex missed the
  template's blockquote lines and re-merged deltas forever).
- `batch-start`/`batch-end` refuse dirty trees (Python silently recorded a
  stale `end` commit).
- `doctor` reports more (readiness backlog, zombie ledger entries,
  `CHANGES.md` drift) and aggregates by default.
- Row writes are atomic and serialized with a cross-platform file lock, so the
  three parallel agents cannot lose each other's rows.

The Python script is frozen as a historical reference and parity harness; it
does not track newer commands. Use the Rust binary.

## Development

```sh
cargo fmt --all
cargo clippy --all-targets -- -D warnings
cargo test
```

`src/roadmap.rs` and `src/frontmatter.rs` are deliberate line-for-line ports of
the Python behaviour; change them only with a parity test update.
