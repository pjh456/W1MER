//! `w1mer mcp`: a stdio MCP server (JSON-RPC 2.0) over the archive.
//!
//! Seven tools mirror the CLI the agents already use — `brief`, `task`,
//! `batch`, `docs`, `graph`, `snapshot`, `commits` — and each tool call runs
//! the same binary as a subprocess. That keeps the server's own stdout a clean
//! JSON-RPC stream (the CLI layer prints human output there) and the tool
//! output byte-identical to the CLI's. Tool-level errors travel through the
//! MCP tool-error channel (`isError: true`), never as a stack trace.

use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use std::io::{BufRead, Write};
use std::path::Path;

const PROTOCOL_VERSION: &str = "2024-11-05";

pub fn run() -> Result<()> {
    let stdin = std::io::stdin();
    let mut out = std::io::stdout();
    for line in stdin.lock().lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        if let Some(resp) = handle_line(&line) {
            writeln!(out, "{resp}")?;
            out.flush()?;
        }
    }
    Ok(())
}

/// One stdin line in, one stdout line out. Notifications (no `id`) get no
/// response; a malformed JSON line gets a parse error with a null id.
fn handle_line(line: &str) -> Option<String> {
    let msg: Value = match serde_json::from_str(line) {
        Ok(v) => v,
        Err(e) => {
            return Some(error_resp(Value::Null, -32700, &format!("parse error: {e}")).to_string());
        }
    };
    let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
    let params = msg.get("params").cloned().unwrap_or(json!({}));
    let id = msg.get("id").cloned();
    let result: Result<Value, (i64, String)> = match method {
        "initialize" => Ok(initialize_result()),
        "tools/list" => Ok(json!({"tools": tools()})),
        "tools/call" => call_tool(&params),
        "ping" => Ok(json!({})),
        _ => Err((-32601, format!("method not found: {method}"))),
    };
    // A notification carries no id and expects no response.
    let id = id?;
    let body = match result {
        Ok(v) => json!({"jsonrpc": "2.0", "id": id, "result": v}),
        Err((code, msg)) => error_resp(id, code, &msg),
    };
    Some(body.to_string())
}

fn error_resp(id: Value, code: i64, msg: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": msg}})
}

fn initialize_result() -> Value {
    json!({
        "protocolVersion": PROTOCOL_VERSION,
        "capabilities": {"tools": {}},
        "serverInfo": {"name": "w1mer", "version": env!("CARGO_PKG_VERSION")},
    })
}

// ---------------------------------------------------------------------------
// Tools
// ---------------------------------------------------------------------------

fn tools() -> Value {
    json!([
        {
            "name": "brief",
            "description": "Hard-budget (<= 200 lines) status card for session \
                            startup: current batch state, open-task counts per \
                            section, the 10 oldest open tasks, and the CI push \
                            counter when present. Self-contained; replaces \
                            reading the task tree + HANDOFF + STATE together.",
            "inputSchema": {"type": "object", "properties": {}, "additionalProperties": false},
        },
        {
            "name": "task",
            "description": "Task tree (.w1mer/tasks/). Actions: list (short default \
                            format: id, state, 60-char title), show (committed \
                            diff base..end, changed files, or a file at base/end), \
                            new (create a task), set (state/effect/section/doc), \
                            defer (record a skip).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": {"type": "string", "enum": ["list", "show", "new", "set", "defer"]},
                    "id": {"type": "string", "description": "Task id; required for show/set/defer."},
                    "type": {"type": "string", "description": "new: row kind (default task); list: state filter."},
                    "state": {"type": "string", "description": "new/set: todo|done|reviewed|issue (project schema wins)."},
                    "effect": {"type": "string", "description": "set: one-line measured effect."},
                    "section": {"type": "string", "description": "new/set: roadmap section."},
                    "parent": {"type": "string", "description": "new: parent task id."},
                    "title": {"type": "string", "description": "new/set: row title."},
                    "doc": {"type": "string", "description": "new/set: doc cell."},
                    "all": {"type": "boolean", "description": "list: show every state."},
                    "files": {"type": "boolean", "description": "show: changed paths with counts instead of the diff."},
                    "brief": {"type": "boolean", "description": "show: three-line batch summary."},
                    "file": {"type": "string", "description": "show: one file's content at an endpoint."},
                    "at": {"type": "string", "enum": ["base", "end"], "description": "show: endpoint for --file."},
                    "lines": {"type": "string", "description": "show: A:B line slice."},
                },
                "required": ["action"],
            },
        },
        {
            "name": "batch",
            "description": "Batch lifecycle. Actions: start/end (boundaries: \
                            dirty-tree guards + project gates), ensure \
                            (idempotent join; does batch start on the \
                            orchestrator's behalf if compacted), role-join \
                            (record role liveness), role-done (record role \
                            exit and run its checklist), status (JSON ledger \
                            view).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": {"type": "string", "enum": ["start", "end", "ensure", "role-join", "role-done", "status"]},
                    "task": {"type": "string", "description": "Task id; required except for status."},
                    "type": {"type": "string", "enum": ["main", "sub"], "description": "start/ensure: batch type (default main)."},
                    "role": {"type": "string", "description": "role-join/role-done: reviewer|implementer|explorer|fixer|mapper."},
                    "allow_dirty": {"type": "boolean", "description": "start: cross the boundary with a dirty tree."},
                    "skip_gates": {"type": "boolean", "description": "start/end/role-done: skip the project gates."},
                },
                "required": ["action"],
            },
        },
        {
            "name": "docs",
            "description": "Typed archive documents (detail/review/perf/bug/... \
                            per the project schema). Actions: new (create an \
                            entry with the canonical id and file name), adopt \
                            (move hand-written docs into the series), retitle \
                            (check/apply the frontmatter + pure-id migration).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": {"type": "string", "enum": ["new", "adopt", "retitle"]},
                    "type": {"type": "string", "description": "new/adopt: document type; required."},
                    "path": {"type": "string", "description": "adopt: source file or directory."},
                    "parent": {"type": "string", "description": "new: parent task id."},
                    "title": {"type": "string", "description": "new: entry title."},
                    "task": {"type": "string", "description": "adopt: task link."},
                    "slug": {"type": "string", "description": "new/adopt: file-name slug."},
                    "domain": {"type": "string", "description": "new/adopt: domain metadata."},
                    "state": {"type": "string", "description": "new/adopt: initial/frontmatter state."},
                    "all": {"type": "boolean", "description": "adopt: every unindexed *.md under path."},
                    "dry_run": {"type": "boolean", "description": "adopt: preview only."},
                    "include_referenced": {"type": "boolean", "description": "adopt: also move task-referenced files."},
                    "no_build": {"type": "boolean", "description": "adopt: skip the doc graph rebuild."},
                    "apply": {"type": "boolean", "description": "retitle: migrate instead of check."},
                },
                "required": ["action"],
            },
        },
        {
            "name": "graph",
            "description": "Doc graph queries. Actions: orphans (structurally \
                            dead docs — no edge to an open task), task (every \
                            doc connected to a task, both directions).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": {"type": "string", "enum": ["orphans", "task"]},
                    "series": {"type": "string", "description": "orphans: restrict to one document type."},
                    "id": {"type": "string", "description": "task: the task id."},
                },
                "required": ["action"],
            },
        },
        {
            "name": "snapshot",
            "description": "Check a task's end commit out into \
                            .w1mer/snapshots/<task> (the reader's stable source \
                            tree). prune removes closed tasks' worktrees.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "task": {"type": "string"},
                    "prune": {"type": "boolean", "description": "Remove the worktrees of closed tasks."},
                },
                "required": ["task"],
            },
        },
        {
            "name": "commits",
            "description": "Every commit in a finished batch's base..end range \
                            (archive-aware), as JSON.",
            "inputSchema": {
                "type": "object",
                "properties": {"task": {"type": "string"}},
                "required": ["task"],
            },
        },
    ])
}

/// Run one tool; errors become the MCP tool-error channel, never a crash.
fn call_tool(params: &Value) -> Result<Value, (i64, String)> {
    let name = params.get("name").and_then(Value::as_str).unwrap_or("");
    let args = params.get("arguments").cloned().unwrap_or(json!({}));
    let cwd = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
    let text = match dispatch(name, &args, &cwd) {
        Ok(text) => text,
        Err(e) => {
            return Ok(json!({
                "content": [{"type": "text", "text": format!("error: {e:#}")}],
                "isError": true,
            }));
        }
    };
    Ok(json!({
        "content": [{"type": "text", "text": text}],
        "isError": false,
    }))
}

fn dispatch(name: &str, args: &Value, cwd: &Path) -> Result<String> {
    match name {
        "brief" => cli(cwd, &["brief"]),
        "task" => task_tool(cwd, args),
        "batch" => batch_tool(cwd, args),
        "docs" => docs_tool(cwd, args),
        "graph" => graph_tool(cwd, args),
        "snapshot" => {
            let task = req(args, "task")?;
            if bool_arg(args, "prune") {
                cli(cwd, &["snapshot", task, "--prune"])
            } else {
                cli(cwd, &["snapshot", task])
            }
        }
        "commits" => {
            let task = req(args, "task")?;
            cli(cwd, &["commits", task, "--json"])
        }
        other => bail!("unknown tool: {other} (brief/task/batch/docs/graph/snapshot/commits)"),
    }
}

fn task_tool(cwd: &Path, args: &Value) -> Result<String> {
    match req(args, "action")? {
        "list" => {
            let mut a = vec!["list".to_string()];
            if let Some(t) = str_arg(args, "type") {
                a.push("--type".to_string());
                a.push(t.to_string());
            }
            if bool_arg(args, "all") {
                a.push("--all".to_string());
            }
            cli_owned(cwd, &a)
        }
        "show" => {
            let id = req(args, "id")?;
            let mut a = vec!["show".to_string(), id.to_string()];
            if bool_arg(args, "files") {
                a.push("--files".to_string());
            }
            if bool_arg(args, "brief") {
                a.push("--brief".to_string());
            }
            for flag in ["file", "at", "lines"] {
                if let Some(v) = str_arg(args, flag) {
                    a.push(format!("--{flag}"));
                    a.push(v.to_string());
                }
            }
            cli_owned(cwd, &a)
        }
        "new" => {
            let kind = str_arg(args, "type").unwrap_or("task");
            let mut a = vec!["new".to_string(), kind.to_string()];
            for flag in [
                "parent", "title", "doc", "slug", "domain", "state", "section",
            ] {
                if let Some(v) = str_arg(args, flag) {
                    a.push(format!("--{flag}"));
                    a.push(v.to_string());
                }
            }
            cli_owned(cwd, &a)
        }
        "set" => {
            let id = req(args, "id")?;
            let kind = str_arg(args, "type").unwrap_or("task");
            let mut a = vec!["set".to_string(), kind.to_string(), id.to_string()];
            for flag in ["state", "effect", "section", "title", "doc", "goal"] {
                if let Some(v) = str_arg(args, flag) {
                    a.push(format!("--{flag}"));
                    a.push(v.to_string());
                }
            }
            cli_owned(cwd, &a)
        }
        "defer" => {
            let id = req(args, "id")?;
            cli(cwd, &["defer", id])
        }
        other => bail!("unknown task action: {other} (list/show/new/set/defer)"),
    }
}

fn batch_tool(cwd: &Path, args: &Value) -> Result<String> {
    match req(args, "action")? {
        "start" | "end" => {
            let task = req(args, "task")?;
            let verb = if args_action_is(args, "start") {
                "start"
            } else {
                "end"
            };
            let mut a = vec!["batch".to_string(), verb.to_string(), task.to_string()];
            if let Some(t) = str_arg(args, "type") {
                a.push("--type".to_string());
                a.push(t.to_string());
            }
            // `batch end` has no dirty-tree guard flag: the boundary commit
            // records HEAD as-is, so allow_dirty only travels with start.
            if bool_arg(args, "allow_dirty") && args_action_is(args, "start") {
                a.push("--allow-dirty".to_string());
            }
            if bool_arg(args, "skip_gates") {
                a.push("--skip-gates".to_string());
            }
            cli_owned(cwd, &a)
        }
        "ensure" => {
            let task = req(args, "task")?;
            let mut a = vec!["batch".to_string(), "ensure".to_string(), task.to_string()];
            if let Some(t) = str_arg(args, "type") {
                a.push("--type".to_string());
                a.push(t.to_string());
            }
            cli_owned(cwd, &a)
        }
        "role-join" => {
            let task = req(args, "task")?;
            let role = req(args, "role")?;
            cli(cwd, &["role", "join", task, role])
        }
        "role-done" => {
            let task = req(args, "task")?;
            let role = req(args, "role")?;
            let mut a = vec![
                "role".to_string(),
                "done".to_string(),
                task.to_string(),
                role.to_string(),
            ];
            if bool_arg(args, "skip_gates") {
                a.push("--skip-gates".to_string());
            }
            cli_owned(cwd, &a)
        }
        "status" => cli(cwd, &["status", "--json"]),
        other => {
            bail!("unknown batch action: {other} (start/end/ensure/role-join/role-done/status)")
        }
    }
}

fn docs_tool(cwd: &Path, args: &Value) -> Result<String> {
    match req(args, "action")? {
        "new" => {
            let kind = req(args, "type")?;
            let mut a = vec!["new".to_string(), kind.to_string()];
            for flag in [
                "parent", "title", "doc", "slug", "domain", "state", "section",
            ] {
                if let Some(v) = str_arg(args, flag) {
                    a.push(format!("--{flag}"));
                    a.push(v.to_string());
                }
            }
            cli_owned(cwd, &a)
        }
        "adopt" => {
            let kind = req(args, "type")?;
            let path = req(args, "path")?;
            let mut a = vec!["adopt".to_string(), kind.to_string(), path.to_string()];
            for flag in ["title", "task", "slug", "domain", "state"] {
                if let Some(v) = str_arg(args, flag) {
                    a.push(format!("--{flag}"));
                    a.push(v.to_string());
                }
            }
            if bool_arg(args, "all") {
                a.push("--all".to_string());
            }
            if bool_arg(args, "dry_run") {
                a.push("--dry-run".to_string());
            }
            if bool_arg(args, "include_referenced") {
                a.push("--include-referenced".to_string());
            }
            if bool_arg(args, "no_build") {
                a.push("--no-build".to_string());
            }
            cli_owned(cwd, &a)
        }
        "retitle" => {
            let mut a = vec!["retitle".to_string()];
            let mode = if bool_arg(args, "apply") {
                "--apply"
            } else {
                "--check"
            };
            a.push(mode.to_string());
            if bool_arg(args, "json") {
                a.push("--json".to_string());
            }
            // `retitle --check` exits 1 when violations remain and reports
            // them on stdout: a clean stdout with a failure exit is the
            // report, a non-empty stderr is the real error.
            cli_soft(cwd, &a)
        }
        other => bail!("unknown docs action: {other} (new/adopt/retitle)"),
    }
}

fn graph_tool(cwd: &Path, args: &Value) -> Result<String> {
    match req(args, "action")? {
        "orphans" => {
            let mut a = vec!["orphans".to_string(), "--json".to_string()];
            if let Some(s) = str_arg(args, "series") {
                a.push("--series".to_string());
                a.push(s.to_string());
            }
            cli_owned(cwd, &a)
        }
        "task" => {
            let id = req(args, "id")?;
            // The graph must be fresh before it answers a doc query.
            cli(cwd, &["build"])?;
            task_docs(cwd, id)
        }
        other => bail!("unknown graph action: {other} (orphans/task)"),
    }
}

/// Every doc connected to a task in either direction, with the edge that
/// connects it. Reads the graph on disk (the caller refreshes it first).
fn task_docs(cwd: &Path, task: &str) -> Result<String> {
    let path = cwd.join(".w1mer").join(crate::cmd::build::GRAPH_NAME);
    let text = std::fs::read_to_string(&path)
        .with_context(|| format!("cannot read {}; run 'w1mer build' first", path.display()))?;
    let graph: Value = serde_json::from_str(&text)?;
    // `.w1mer/`-relative path -> doc node, for the endpoint lookup.
    let mut by_rel: std::collections::BTreeMap<String, Value> = std::collections::BTreeMap::new();
    for node in graph["nodes"].as_array().into_iter().flatten() {
        if node["kind"] == "doc" {
            let rel = node["path"]
                .as_str()
                .unwrap_or("")
                .trim_start_matches(".w1mer/")
                .to_string();
            by_rel.insert(rel, node.clone());
        }
    }
    let target = format!("task:{task}");
    let mut docs = Vec::new();
    for e in graph["edges"].as_array().into_iter().flatten() {
        let (from, to) = (
            e["from"].as_str().unwrap_or(""),
            e["to"].as_str().unwrap_or(""),
        );
        let (doc_key, peer) = if from == target {
            (to, from)
        } else if to == target {
            (from, to)
        } else {
            continue;
        };
        let Some(rel) = doc_key.strip_prefix("doc:") else {
            continue;
        };
        let node = by_rel.get(rel);
        docs.push(json!({
            "path": format!(".w1mer/{rel}"),
            "id": node.map(|n| n["id"].clone()).unwrap_or(Value::Null),
            "type": node.map(|n| n["type"].clone()).unwrap_or(Value::Null),
            "via": e["via"],
            "peer": peer,
        }));
    }
    docs.sort_by(|a, b| {
        a["path"]
            .as_str()
            .unwrap_or("")
            .cmp(b["path"].as_str().unwrap_or(""))
    });
    Ok(serde_json::to_string_pretty(
        &json!({"task": task, "docs": docs}),
    )?)
}

// ---------------------------------------------------------------------------
// Argument + subprocess helpers
// ---------------------------------------------------------------------------

fn str_arg<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key).and_then(Value::as_str)
}

fn bool_arg(args: &Value, key: &str) -> bool {
    args.get(key).and_then(Value::as_bool).unwrap_or(false)
}

fn req<'a>(args: &'a Value, key: &str) -> Result<&'a str> {
    str_arg(args, key).ok_or_else(|| anyhow::anyhow!("missing required argument: {key}"))
}

fn args_action_is(args: &Value, action: &str) -> bool {
    str_arg(args, "action") == Some(action)
}

/// Run the same binary with the given arguments; the tool output is exactly
/// the CLI's stdout, and a CLI failure becomes the tool error.
fn cli(cwd: &Path, args: &[&str]) -> Result<String> {
    let exe = std::env::current_exe().context("cannot resolve the current executable")?;
    let out = std::process::Command::new(exe)
        .args(args)
        .current_dir(cwd)
        .output()
        .context("cannot run the w1mer binary")?;
    if !out.status.success() {
        bail!("{}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).to_string())
}

fn cli_owned(cwd: &Path, args: &[String]) -> Result<String> {
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    cli(cwd, &refs)
}

/// Like [`cli`], but a failed exit with empty stderr returns the stdout
/// anyway: `retitle --check` reports violations on stdout and exits 1, so
/// the report must reach the model instead of an empty error.
fn cli_soft(cwd: &Path, args: &[String]) -> Result<String> {
    let exe = std::env::current_exe().context("cannot resolve the current executable")?;
    let out = std::process::Command::new(exe)
        .args(args)
        .current_dir(cwd)
        .output()
        .context("cannot run the w1mer binary")?;
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
    if !out.status.success() && !stderr.is_empty() {
        bail!("{stderr}");
    }
    Ok(stdout)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tools_carry_names_descriptions_and_schemas() {
        let tools = tools();
        let arr = tools.as_array().unwrap();
        assert_eq!(arr.len(), 7);
        let names: Vec<&str> = arr.iter().map(|t| t["name"].as_str().unwrap()).collect();
        assert_eq!(
            names,
            ["brief", "task", "batch", "docs", "graph", "snapshot", "commits"]
        );
        for t in arr {
            assert!(t["description"].as_str().is_some_and(|d| d.len() > 20));
            assert_eq!(t["inputSchema"]["type"], "object");
        }
    }

    #[test]
    fn jsonrpc_roundtrip() {
        let resp = handle_line(r#"{"jsonrpc":"2.0","id":1,"method":"initialize"}"#).unwrap();
        let v: Value = serde_json::from_str(&resp).unwrap();
        assert_eq!(v["id"], 1);
        assert_eq!(v["result"]["serverInfo"]["name"], "w1mer");
        assert!(v["result"]["capabilities"]["tools"] != Value::Null);

        // A notification gets no response.
        assert!(handle_line(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#).is_none());
        // An unknown method is a protocol error.
        let resp = handle_line(r#"{"jsonrpc":"2.0","id":2,"method":"nope"}"#).unwrap();
        let v: Value = serde_json::from_str(&resp).unwrap();
        assert_eq!(v["error"]["code"], -32601);
        // Malformed JSON is a parse error.
        let resp = handle_line("{oops").unwrap();
        let v: Value = serde_json::from_str(&resp).unwrap();
        assert_eq!(v["error"]["code"], -32700);
    }

    #[test]
    fn unknown_tool_travels_the_error_channel() {
        let params = json!({"name": "nope", "arguments": {}});
        let result = call_tool(&params).unwrap();
        assert_eq!(result["isError"], true);
        assert!(result["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("unknown tool"));
    }
}
