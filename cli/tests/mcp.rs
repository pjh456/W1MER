//! End-to-end tests for the stdio MCP server: spawn `w1mer mcp`, drive a
//! JSON-RPC session over stdin/stdout, and assert the response shapes.

use serde_json::{json, Value};
use std::io::{BufRead, Write};
use std::path::Path;
use std::process::{Child, Command, Stdio};

struct Session {
    child: Child,
    stdin: std::process::ChildStdin,
    reader: std::io::BufReader<std::process::ChildStdout>,
}

impl Session {
    fn new(dir: &Path) -> Self {
        let mut child = Command::new(assert_cmd::cargo::cargo_bin("w1mer"))
            .arg("mcp")
            .current_dir(dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let reader = std::io::BufReader::new(stdout);
        Session {
            child,
            stdin,
            reader,
        }
    }

    /// Send one request and read the one response line it produces.
    fn call(&mut self, req: Value) -> Value {
        writeln!(self.stdin, "{req}").unwrap();
        self.stdin.flush().unwrap();
        let mut line = String::new();
        self.reader.read_line(&mut line).unwrap();
        assert!(!line.is_empty(), "the server closed stdout");
        serde_json::from_str(&line).unwrap_or_else(|e| panic!("bad JSON {line}: {e}"))
    }

    fn request(&self, id: i64, method: &str, params: Value) -> Value {
        json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn fixture() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let git = |args: &[&str]| {
        let st = Command::new("git")
            .args(args)
            .current_dir(dir.path())
            .status()
            .unwrap();
        assert!(st.success(), "git {args:?} failed");
    };
    git(&["init", "-q"]);
    git(&["config", "user.email", "t@example.invalid"]);
    git(&["config", "user.name", "test"]);
    let out = Command::new(assert_cmd::cargo::cargo_bin("w1mer"))
        .arg("init")
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    git(&["add", "-A"]);
    git(&["commit", "-qm", "init: scaffold"]);
    dir
}

#[test]
fn initialize_tools_list_and_calls_roundtrip() {
    let dir = fixture();
    let mut s = Session::new(dir.path());

    // initialize: protocol version, tools capability, server identity.
    let resp = s.call(s.request(1, "initialize", json!({})));
    assert_eq!(resp["jsonrpc"], "2.0");
    assert_eq!(resp["id"], 1);
    assert!(resp["result"]["protocolVersion"].as_str().is_some());
    assert!(resp["result"]["capabilities"]["tools"] != Value::Null);
    assert_eq!(resp["result"]["serverInfo"]["name"], "w1mer");

    // tools/list: the seven tools, each with a description and an object schema.
    let resp = s.call(s.request(2, "tools/list", json!({})));
    let tools = resp["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 7);
    let names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert_eq!(
        names,
        ["brief", "task", "batch", "docs", "graph", "snapshot", "commits"]
    );
    for t in tools {
        assert!(t["description"].as_str().is_some_and(|d| !d.is_empty()));
        assert_eq!(t["inputSchema"]["type"], "object");
    }

    // tools/call brief: the status card travels as text content.
    let resp = s.call(s.request(3, "tools/call", json!({"name": "brief", "arguments": {}})));
    assert_eq!(resp["result"]["isError"], false);
    let text = resp["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("## batch"), "{text}");

    // tools/call task: create a row, then list it back.
    let resp = s.call(s.request(
        4,
        "tools/call",
        json!({"name": "task", "arguments": {"action": "new", "title": "MCP 任务"}}),
    ));
    assert_eq!(resp["result"]["isError"], false, "{resp}");
    assert!(resp["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("added task 01"));
    let resp = s.call(s.request(
        5,
        "tools/call",
        json!({"name": "task", "arguments": {"action": "list"}}),
    ));
    assert!(resp["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("MCP 任务"));

    // A failing tool travels the error channel, not a protocol error.
    let resp = s.call(s.request(
        6,
        "tools/call",
        json!({"name": "task", "arguments": {"action": "show", "id": "99"}}),
    ));
    assert_eq!(resp["result"]["isError"], true);
    assert!(resp["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("not in STATE.json"));

    // The batch lifecycle works through the tool too.
    let resp = s.call(s.request(
        7,
        "tools/call",
        json!({"name": "batch", "arguments": {"action": "start", "task": "01"}}),
    ));
    assert_eq!(resp["result"]["isError"], false, "{resp}");
    let resp = s.call(s.request(
        8,
        "tools/call",
        json!({"name": "batch", "arguments": {"action": "status"}}),
    ));
    assert_eq!(resp["result"]["isError"], false);
    let status: Value =
        serde_json::from_str(resp["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(status["current"], "01");

    // The graph tool: orphans reports the dead-doc list as JSON (empty here:
    // the fixture has no docs yet), and task lists a task's connected docs.
    let resp = s.call(s.request(
        9,
        "tools/call",
        json!({"name": "graph", "arguments": {"action": "orphans"}}),
    ));
    assert_eq!(resp["result"]["isError"], false, "{resp}");
    let orphans: Value =
        serde_json::from_str(resp["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(orphans["count"], 0);
    let resp = s.call(s.request(
        10,
        "tools/call",
        json!({"name": "graph", "arguments": {"action": "task", "id": "01"}}),
    ));
    assert_eq!(resp["result"]["isError"], false, "{resp}");
    let connected: Value =
        serde_json::from_str(resp["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(connected["task"], "01");
}
