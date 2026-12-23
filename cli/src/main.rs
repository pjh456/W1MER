//! W1MER CLI — Only one Writer, Many Explorers Read.
//!
//! A single self-contained binary: templates and host agent definitions are
//! embedded, so `init` and `install` never depend on the skill directory.
//! The domain logic lives in the `w1mer` library; this file only parses
//! arguments and dispatches.

use anyhow::{bail, Result};
use clap::{Parser, Subcommand};
use std::path::PathBuf;

use w1mer::cmd;
use w1mer::cmd::adopt::AdoptArgs;
use w1mer::cmd::batch_cmds::{EndArgs, StartArgs};
use w1mer::cmd::install::InstallArgs;
use w1mer::cmd::new::NewArgs;
use w1mer::cmd::roadmap_cmds::SetTaskArgs;
use w1mer::cmd::show::ShowArgs;
use w1mer::schema::Schema;
use w1mer::state::BatchType;
use w1mer::util;

#[derive(Parser)]
#[command(
    name = "w1mer",
    version,
    about = "W1MER archive & batch CLI (Only one Writer, Many Explorers Read)",
    disable_help_subcommand = true
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Scaffold .w1mer/ from templates embedded in this binary
    Init,
    /// Run the stdio MCP server (JSON-RPC 2.0) exposing the archive as tools
    Mcp,
    /// Scaffold .w1mer/artifact_registry.yaml (the batch start copy rules)
    #[command(name = "artifact-init")]
    ArtifactInit,
    /// Install host agent definitions and this CLI
    Install {
        #[arg(long, default_value = "opencode")]
        host: String,
        #[arg(long)]
        no_cli: bool,
        #[arg(long)]
        link: bool,
        #[arg(long)]
        bin_dir: Option<String>,
        #[arg(long = "list")]
        list_only: bool,
        /// Explicit agent directory (project-scoped install, single host only)
        #[arg(long)]
        dir: Option<String>,
        /// Print what would change without writing
        #[arg(long)]
        dry_run: bool,
    },
    /// Batch lifecycle: boundaries and idempotent joins
    Batch {
        #[command(subcommand)]
        cmd: BatchCmd,
    },
    /// Check a task's end commit out into .w1mer/snapshots/<task> (reader source tree)
    Snapshot {
        task: String,
        /// Remove the worktrees of closed tasks
        #[arg(long)]
        prune: bool,
    },
    /// Run cargo with an isolated CARGO_TARGET_DIR (reader builds)
    Cargo {
        /// Arguments passed through to cargo
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Role liveness for the current batch
    Role {
        #[command(subcommand)]
        cmd: RoleCmd,
    },
    /// Show the current batch state and completeness
    Status {
        #[arg(long)]
        json: bool,
    },
    /// Print the three-role scheduling table for the next batch
    Next {
        #[arg(long)]
        json: bool,
    },
    /// Hard-budget status card for sub-agent startup (<= 200 lines)
    Brief,
    /// Show a task's committed diff (base..end) or a file at an endpoint
    Show {
        task: String,
        #[arg(long)]
        stat: bool,
        /// List changed files with added/deleted counts instead of a diff
        #[arg(long)]
        files: bool,
        #[arg(long)]
        file: Option<String>,
        #[arg(long, default_value = "end")]
        at: String,
        /// Slice a file to `A:B` (1-based, inclusive)
        #[arg(long)]
        lines: Option<String>,
        /// Do not hide paths matched by schema show_exclude
        #[arg(long)]
        all_files: bool,
        /// Machine-readable output
        #[arg(long)]
        json: bool,
        /// Three-line summary: task + title, state + first Effect sentence, commit count
        #[arg(long)]
        brief: bool,
    },
    /// List the commits in a finished batch
    Commits {
        task: String,
        #[arg(long)]
        json: bool,
    },
    /// Create an archive entry
    New {
        #[arg(value_name = "TYPE")]
        kind: String,
        #[arg(long)]
        parent: Option<String>,
        #[arg(long)]
        title: Option<String>,
        #[arg(long)]
        doc: Option<String>,
        #[arg(long)]
        slug: Option<String>,
        #[arg(long)]
        domain: Option<String>,
        #[arg(long)]
        state: Option<String>,
        #[arg(long)]
        section: Option<String>,
    },
    /// Adopt a hand-written document into a type's canonical series
    Adopt {
        #[arg(value_name = "TYPE")]
        kind: String,
        path: String,
        #[arg(long)]
        title: Option<String>,
        #[arg(long)]
        slug: Option<String>,
        #[arg(long)]
        task: Option<String>,
        #[arg(long)]
        domain: Option<String>,
        #[arg(long)]
        state: Option<String>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        no_build: bool,
        /// Adopt every unindexed `*.md` under the given directory
        #[arg(long)]
        all: bool,
        /// Also adopt files that task doc fields point at
        #[arg(long)]
        include_referenced: bool,
    },
    /// Update an entry's state (task also accepts --effect)
    Set {
        #[arg(value_name = "TYPE")]
        kind: String,
        id: String,
        #[arg(long)]
        state: Option<String>,
        #[arg(long)]
        effect: Option<String>,
        #[arg(long)]
        section: Option<String>,
        #[arg(long)]
        register_if_missing: bool,
        #[arg(long)]
        title: Option<String>,
        #[arg(long)]
        doc: Option<String>,
        /// Do not auto-close/reopen ancestors when the subtree changes
        #[arg(long = "no-auto-parent", visible_alias = "no-auto-close")]
        no_auto_parent: bool,
        /// Replace the task goal (max 3 sentences)
        #[arg(long)]
        goal: Option<String>,
        /// Replace the acceptance criteria (repeatable; each item max 40 chars)
        #[arg(long = "acceptance")]
        acceptance: Vec<String>,
    },
    /// List entries (task default: todo + issue)
    List {
        #[arg(long = "type")]
        kind: Option<String>,
        #[arg(long)]
        all: bool,
        #[arg(long)]
        todo: bool,
        #[arg(long)]
        done: bool,
        #[arg(long)]
        issue: bool,
        #[arg(long)]
        reviewed: bool,
        /// Include sections named in schema frozen_sections
        #[arg(long)]
        include_frozen: bool,
        /// Machine-readable output
        #[arg(long)]
        json: bool,
        /// Full task rows (star marker, defer column, untruncated titles)
        #[arg(long)]
        full: bool,
        /// Print one task's full row (title, doc, state, defer, effect)
        #[arg(long, value_name = "ID")]
        id: Option<String>,
    },
    /// Increment a task's defer counter (it was skipped)
    Defer { id: String },
    /// Re-sort the task tree by (defer desc, id asc); closed tasks sink
    #[command(name = "re-rank")]
    ReRank,
    /// Migrate legacy docs: complete frontmatter, pure-id filenames,
    /// rewrite every reference (`--check` reports, `--apply` migrates)
    Retitle {
        /// Report violations and change nothing (the default)
        #[arg(long)]
        check: bool,
        /// Migrate: frontmatter, pure-id filenames, reference rewrite
        #[arg(long)]
        apply: bool,
        /// Machine-readable output
        #[arg(long)]
        json: bool,
    },
    /// Retire the series directories into the task tree: `--plan` prints
    /// the doc -> target mapping, `--apply` moves, rewrites references and
    /// prunes the emptied dirs (no build, no commit — the orchestrator
    /// closes the wave)
    Relocate {
        /// Print the mapping table; change nothing
        #[arg(long)]
        plan: bool,
        /// Move the docs, rewrite references, prune empty series dirs
        #[arg(long)]
        apply: bool,
        /// Restrict to one series type
        #[arg(long = "series")]
        series: Option<String>,
        /// Explicit source path (repeatable)
        #[arg(long = "doc")]
        docs: Vec<String>,
        /// Machine-readable output
        #[arg(long)]
        json: bool,
        /// Move ambiguous docs to their lowest task id instead of skipping
        #[arg(long = "no-verify")]
        no_verify: bool,
    },
    /// Task tree maintenance commands
    Roadmap {
        #[command(subcommand)]
        cmd: RoadmapCmd,
    },
    /// Rebuild .w1mer/doc_graph.json (the series INDEX files are retired)
    Build,
    /// List structurally dead documents (no edge to an open task)
    Orphans {
        /// Restrict to one document type
        #[arg(long)]
        series: Option<String>,
        /// Pack into .w1mer/archive/gc_<date>.tar.zst and remove from the hot tree
        #[arg(long)]
        archive: bool,
        /// Machine-readable output
        #[arg(long)]
        json: bool,
    },
    /// Verification lists: structural dead, anchor dead, suspicious; --touch stamps a doc
    Staleness {
        /// Print the three lists (the default)
        #[arg(long)]
        report: bool,
        /// Only the docs the batch's base..end range touches (reviewer input)
        #[arg(long)]
        touched: bool,
        /// Stamp a doc's verified_at with the current HEAD short hash
        #[arg(long, value_name = "DOC")]
        touch: Option<String>,
        /// Machine-readable output
        #[arg(long)]
        json: bool,
    },
    /// Append one architecture-impact delta to CHANGES.md
    Delta {
        /// Target module name from codebase/INDEX.md
        #[arg(short, long)]
        module: Option<String>,
        /// One-line description of what changed
        text: String,
    },
    /// Compact architecture deltas into per-module codebase docs
    Sync {
        #[arg(long)]
        apply: bool,
        #[arg(long)]
        json: bool,
    },
    /// Check archive/install health (optionally repair)
    Doctor {
        #[arg(long)]
        json: bool,
        /// List every finding instead of aggregating readiness/drift warnings
        #[arg(long)]
        verbose: bool,
        /// Repair parent/child contradictions and rebuild every INDEX first
        #[arg(long)]
        fix: bool,
    },
    /// Run the project gates declared in schema.yaml
    Gate {
        #[arg(long, default_value = "batch_end")]
        phase: String,
        /// Role for the role_start/role_done phases
        #[arg(long)]
        role: Option<String>,
    },
    /// Lint the task-side documents against their role templates
    /// (report-only: legacy docs are listed, never rejected)
    Lint {
        /// Machine-readable output
        #[arg(long)]
        json: bool,
    },
    /// Fail unless this binary is at least <version> (skill/binary drift guard)
    Require {
        #[arg(long)]
        min: String,
    },
    /// Move closed task trees into tasks_archive/ and trim STATE.json
    Archive {
        #[arg(long, default_value_t = 20)]
        keep_recent: usize,
        #[arg(long)]
        dry_run: bool,
    },
}

fn kind_of(raw: &str) -> Result<BatchType> {
    BatchType::parse(raw).ok_or_else(|| anyhow::anyhow!("--type must be main or sub, got '{raw}'"))
}

#[derive(Subcommand)]
enum BatchCmd {
    /// Record the batch boundary commit (gates completeness)
    Start {
        task: String,
        #[arg(long = "type", default_value = "main")]
        kind: String,
        /// Proceed even with a dirty working tree (interrupted-batch recovery)
        #[arg(long)]
        allow_dirty: bool,
        #[arg(long)]
        skip_gates: bool,
    },
    /// Close the current task (end = HEAD)
    End {
        task: String,
        /// Close even with a dirty working tree (not recommended)
        #[arg(long)]
        allow_dirty: bool,
        #[arg(long)]
        skip_gates: bool,
    },
    /// Idempotently make this task current (sub-agent startup)
    Ensure {
        task: String,
        #[arg(long = "type", default_value = "main")]
        kind: String,
    },
}

#[derive(Subcommand)]
enum RoleCmd {
    /// Record a role as launched (sub-agent startup)
    Join { task: String, role: String },
    /// Record a role as done (sub-agent exit) and run its exit checklist
    Done {
        task: String,
        role: String,
        #[arg(long)]
        skip_gates: bool,
    },
}

#[derive(Subcommand)]
enum RoadmapCmd {
    /// Shrink oversized title/effect fields; the title overflow moves into
    /// the task's body (`--check` reports, `--apply` migrates)
    Trim {
        /// Report violations and change nothing (the default)
        #[arg(long)]
        check: bool,
        /// Trim the tasks and append the overflow to their bodies
        #[arg(long)]
        apply: bool,
        /// Machine-readable output
        #[arg(long)]
        json: bool,
    },
    /// Regenerate the ROADMAP.md view from .w1mer/tasks/ (the file is a
    /// read-only export; edit tasks through the CLI instead)
    Export {
        /// Write the view to this file instead of printing it
        #[arg(long, value_name = "PATH")]
        out: Option<PathBuf>,
        /// Compare the generated view with the file on disk (read-only; exit 1 when stale)
        #[arg(long)]
        check: bool,
    },
    /// One-time migration: split ROADMAP.md / ROADMAP_ARCHIVE.md tables into
    /// the nested .w1mer/tasks/ tree. Every level materializes its own
    /// task.toml (a parent is a task of its own, so subdividing a task only
    /// adds a subdirectory); existing task files are skipped, the Markdown
    /// files stay as they are.
    Migrate,
}

fn parse_lines(raw: &str) -> Result<(usize, usize)> {
    let (a, b) = raw
        .split_once(':')
        .ok_or_else(|| anyhow::anyhow!("--lines expects A:B, got '{raw}'"))?;
    let a: usize = a.trim().parse()?;
    let b: usize = b.trim().parse()?;
    if a == 0 || b < a {
        bail!("--lines expects 1 <= A <= B, got '{raw}'");
    }
    Ok((a, b))
}

fn real_main() -> Result<i32> {
    let cli = Cli::parse();
    let cwd: PathBuf = std::env::current_dir()?;

    // Commands that do not need an initialized archive.
    match &cli.cmd {
        Cmd::Init => {
            cmd::init::run(&cwd)?;
            return Ok(0);
        }
        Cmd::Mcp => {
            cmd::mcp::run()?;
            return Ok(0);
        }
        Cmd::Install {
            host,
            no_cli,
            link,
            bin_dir,
            list_only,
            dir,
            dry_run,
        } => {
            cmd::install::run(&InstallArgs {
                host: host.clone(),
                no_cli: *no_cli,
                link: *link,
                bin_dir: bin_dir.clone(),
                list_only: *list_only,
                dir: dir.clone(),
                dry_run: *dry_run,
            })?;
            return Ok(0);
        }
        _ => {}
    }

    if let Cmd::Require { min } = &cli.cmd {
        let current = env!("CARGO_PKG_VERSION");
        if !util::version_ge(current, min) {
            bail!(
                "w1mer {current} is older than the skill requires ({min}); \
                 install the matching release: https://github.com/pjh456/W1MER/releases"
            );
        }
        println!("w1mer {current} (>= {min})");
        return Ok(0);
    }

    // `Init`/`Install` above need the real cwd; every archive command works
    // from any subdirectory of an initialized project.
    let cwd = util::find_project_root(&cwd);
    let schema = Schema::load(&cwd)?;

    match &cli.cmd {
        Cmd::Init | Cmd::Install { .. } => unreachable!(),
        Cmd::Mcp => unreachable!(),
        Cmd::ArtifactInit => cmd::artifact::run_init(&cwd)?,
        Cmd::Batch { cmd } => match cmd {
            BatchCmd::Start {
                task,
                kind,
                allow_dirty,
                skip_gates,
            } => cmd::batch_cmds::run_batch_start(
                &cwd,
                &schema,
                &StartArgs {
                    task,
                    kind: kind_of(kind)?,
                    allow_dirty: *allow_dirty,
                    skip_gates: *skip_gates,
                },
            )?,
            BatchCmd::End {
                task,
                allow_dirty,
                skip_gates,
            } => cmd::batch_cmds::run_batch_end(
                &cwd,
                &schema,
                &EndArgs {
                    task,
                    allow_dirty: *allow_dirty,
                    skip_gates: *skip_gates,
                },
            )?,
            BatchCmd::Ensure { task, kind } => cmd::batch_cmds::run_ensure(
                &cwd,
                &StartArgs {
                    task,
                    kind: kind_of(kind)?,
                    allow_dirty: true,
                    skip_gates: true,
                },
            )?,
        },
        Cmd::Snapshot { task, prune } => cmd::snapshot::run_snapshot(&cwd, task, *prune)?,
        Cmd::Cargo { args } => return cmd::cargo::run_cargo(args),
        Cmd::Role { cmd } => match cmd {
            RoleCmd::Join { task, role } => cmd::batch_cmds::run_role_join(&cwd, task, role)?,
            RoleCmd::Done {
                task,
                role,
                skip_gates,
            } => cmd::batch_cmds::run_role_done(&cwd, task, role, *skip_gates)?,
        },
        Cmd::Status { json } => cmd::batch_cmds::run_status(&cwd, *json)?,
        Cmd::Next { json } => cmd::scheduler::run_next(&cwd, &schema, *json)?,
        Cmd::Brief => cmd::brief::run_brief(&cwd, &schema)?,
        Cmd::Show {
            task,
            stat,
            files,
            file,
            at,
            lines,
            all_files,
            json,
            brief,
        } => {
            if !matches!(at.as_str(), "base" | "end") {
                bail!("--at must be base or end");
            }
            let lines = lines.as_deref().map(parse_lines).transpose()?;
            cmd::show::run_show(
                &cwd,
                &schema,
                &ShowArgs {
                    task,
                    stat: *stat,
                    files: *files,
                    file: file.as_deref(),
                    at,
                    lines,
                    all_files: *all_files,
                    json: *json,
                    brief: *brief,
                },
            )?
        }
        Cmd::Commits { task, json } => cmd::show::run_commits(&cwd, task, *json)?,
        Cmd::New {
            kind,
            parent,
            title,
            doc,
            slug,
            domain,
            state,
            section,
        } => cmd::new::run_new(
            &cwd,
            &schema,
            &NewArgs {
                kind,
                parent: parent.as_deref(),
                title: title.as_deref(),
                doc: doc.as_deref(),
                slug: slug.as_deref(),
                domain: domain.as_deref(),
                state: state.as_deref(),
                section: section.as_deref(),
            },
        )?,
        Cmd::Adopt {
            kind,
            path,
            title,
            slug,
            task,
            domain,
            state,
            dry_run,
            no_build,
            all,
            include_referenced,
        } => cmd::adopt::run_adopt(
            &cwd,
            &schema,
            &AdoptArgs {
                kind,
                path,
                title: title.as_deref(),
                slug: slug.as_deref(),
                task: task.as_deref(),
                domain: domain.as_deref(),
                state: state.as_deref(),
                dry_run: *dry_run,
                no_build: *no_build,
                all: *all,
                include_referenced: *include_referenced,
            },
        )?,
        Cmd::Set {
            kind,
            id,
            state,
            effect,
            section,
            register_if_missing,
            title,
            doc,
            no_auto_parent,
            goal,
            acceptance,
        } => {
            if kind == "task" {
                let register = if *register_if_missing {
                    true
                } else {
                    schema.default_bool("set", "register_if_missing", false)
                };
                cmd::roadmap_cmds::run_set_task(
                    &cwd,
                    &schema,
                    &SetTaskArgs {
                        id,
                        state: state.as_deref(),
                        effect: effect.as_deref(),
                        section: section.as_deref(),
                        register_if_missing: register,
                        title: title.as_deref(),
                        doc: doc.as_deref(),
                        auto_close: !*no_auto_parent,
                        goal: goal.as_deref(),
                        acceptance: acceptance.clone(),
                    },
                )?
            } else {
                if section.is_some() || effect.is_some() || *register_if_missing {
                    bail!("--effect/--section/--register-if-missing only apply to tasks");
                }
                cmd::set::run_set(&cwd, &schema, kind, id, state.as_deref())?
            }
        }
        Cmd::List {
            kind,
            all,
            todo,
            done,
            issue,
            reviewed,
            include_frozen,
            json,
            full,
            id,
        } => {
            let shown =
                cmd::roadmap_cmds::shown_states(&schema, *all, *todo, *done, *issue, *reviewed);
            cmd::list::run_list(
                &cwd,
                &schema,
                kind.as_deref(),
                &shown,
                *include_frozen,
                *json,
                *full,
                *all,
                id.as_deref(),
            )?
        }
        Cmd::Defer { id } => cmd::roadmap_cmds::run_defer(&cwd, id)?,
        Cmd::ReRank => cmd::roadmap_cmds::run_re_rank(&cwd, &schema)?,
        Cmd::Retitle { check, apply, json } => {
            return cmd::retitle::run(
                &cwd,
                &schema,
                &cmd::retitle::RetitleArgs {
                    check: *check,
                    apply: *apply,
                    json: *json,
                },
            )
        }
        Cmd::Relocate {
            plan,
            apply,
            series,
            docs,
            json,
            no_verify,
        } => cmd::relocate::run(
            &cwd,
            &schema,
            &cmd::relocate::RelocateArgs {
                plan: *plan,
                apply: *apply,
                series: series.as_deref(),
                docs: docs.iter().map(String::as_str).collect(),
                json: *json,
                no_verify: *no_verify,
            },
        )?,
        Cmd::Roadmap { cmd } => match cmd {
            RoadmapCmd::Trim { check, apply, json } => {
                return cmd::trim::run(
                    &cwd,
                    &schema,
                    &cmd::trim::TrimArgs {
                        check: *check,
                        apply: *apply,
                        json: *json,
                    },
                )
            }
            RoadmapCmd::Export { out, check } => {
                return cmd::export::run(
                    &cwd,
                    &schema,
                    &cmd::export::ExportArgs {
                        out: out.clone(),
                        check: *check,
                    },
                )
            }
            RoadmapCmd::Migrate => cmd::migrate::run(&cwd, &schema)?,
        },
        Cmd::Build => cmd::build::run_build(&cwd, &schema)?,
        Cmd::Orphans {
            series,
            archive,
            json,
        } => cmd::orphans::run(
            &cwd,
            &schema,
            &cmd::orphans::OrphansArgs {
                series: series.clone(),
                json: *json,
                archive: *archive,
            },
        )?,
        Cmd::Staleness {
            report,
            touched,
            touch,
            json,
        } => cmd::staleness::run(
            &cwd,
            &schema,
            &cmd::staleness::StalenessArgs {
                report: *report,
                touched: *touched,
                touch: touch.clone(),
                json: *json,
            },
        )?,
        Cmd::Delta { module, text } => {
            cmd::codebase::run_delta(&cwd, &schema, module.as_deref(), text)?
        }
        Cmd::Sync { apply, json } => cmd::codebase::run_sync(&cwd, &schema, *apply, *json)?,
        Cmd::Doctor { json, verbose, fix } => {
            return cmd::doctor::run(&cwd, &schema, *json, *verbose, *fix)
        }
        Cmd::Gate { phase, role } => cmd::gate::run(&cwd, &schema, phase, role.as_deref())?,
        Cmd::Lint { json } => cmd::lint::run(&cwd, &schema, *json)?,
        Cmd::Require { .. } => unreachable!(),
        Cmd::Archive {
            keep_recent,
            dry_run,
        } => cmd::archive_cmd::run(
            &cwd,
            &schema,
            &cmd::archive_cmd::ArchiveArgs {
                keep_recent: *keep_recent,
                dry_run: *dry_run,
            },
        )?,
    }
    Ok(0)
}

fn main() {
    // `w1mer list | head` closes stdout early; the print macros then panic
    // with Broken pipe. Match the Python CLI and exit quietly instead.
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let broken_pipe = [
            info.payload().downcast_ref::<&str>().copied(),
            info.payload().downcast_ref::<String>().map(String::as_str),
        ]
        .into_iter()
        .flatten()
        .any(|msg| msg.contains("Broken pipe"));
        if broken_pipe {
            std::process::exit(0);
        }
        default_hook(info);
    }));
    match real_main() {
        Ok(code) => std::process::exit(code),
        Err(e) => {
            eprintln!("error: {e:#}");
            std::process::exit(1);
        }
    }
}
