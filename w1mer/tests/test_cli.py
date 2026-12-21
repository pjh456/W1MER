#!/usr/bin/env python3
"""Regression tests for the w1mer CLI (stdlib only).

Run from the skill package root against the reference Python CLI:

    python3 -m unittest discover -s tests -v

Point `W1MER_CLI` at the Rust binary to run the same suite as a parity check:

    W1MER_CLI=../cli/target/release/w1mer python3 -m unittest discover -s tests -v
"""

import json
import os
import shlex
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
# `W1MER_CLI` lets the same black-box suite drive the Rust binary:
#   W1MER_CLI=../cli/target/release/w1mer python3 -m unittest discover -s tests -v
CLI = os.environ.get("W1MER_CLI") or str(ROOT / "scripts" / "w1mer.py")
if os.environ.get("W1MER_CLI"):
    CLI_CMD = shlex.split(CLI)
    # Tests run the CLI inside temporary folders, so a relative `W1MER_CLI`
    # (as the docs show) must be pinned against the invocation directory.
    if not os.path.isabs(CLI_CMD[0]) and os.path.exists(CLI_CMD[0]):
        CLI_CMD[0] = os.path.abspath(CLI_CMD[0])
else:
    CLI_CMD = [sys.executable, CLI]


class CliTest(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.dir = Path(self._tmp.name)
        self.run_cli("init")
        self.git("init", "-q")
        self.git("config", "user.email", "t@example.invalid")
        self.git("config", "user.name", "test")
        self.git("add", "-A")
        self.git("commit", "-qm", "init")

    def tearDown(self):
        self._tmp.cleanup()

    def run_cli(self, *args, check=True):
        out = subprocess.run(
            [*CLI_CMD, *args],
            cwd=self.dir, capture_output=True, text=True,
        )
        if check and out.returncode != 0:
            self.fail(f"w1mer {' '.join(args)} failed:\n{out.stdout}\n{out.stderr}")
        return out

    def git(self, *args):
        subprocess.run(["git", *args], cwd=self.dir, check=True, capture_output=True)

    def state(self):
        return json.loads((self.dir / ".w1mer" / "STATE.json").read_text())

    def test_sequence_id_ignores_parent_and_legacy_names(self):
        """A `{seq:N}` type must never turn `--parent` into a literal id."""
        detail = self.dir / ".w1mer" / "detail"
        detail.mkdir(parents=True, exist_ok=True)
        # The old buggy CLI left a file whose frontmatter id was the raw
        # template. It must not block (or be counted by) the sequence scan.
        (detail / "{seq:02}_legacy.md").write_text(
            "---\nid: {seq:02}\ntitle: legacy\nstate: active\n---\n# legacy\n"
        )
        self.run_cli("new", "detail", "--parent", "231.14", "--title", "测试A")
        self.run_cli("new", "detail", "--parent", "231.14", "--title", "测试B")
        self.assertTrue((detail / "01.md").exists())
        self.assertTrue((detail / "02.md").exists())
        self.run_cli("build")
        graph = json.loads((self.dir / ".w1mer" / "doc_graph.json").read_text())
        titles = {n["id"]: n["title"] for n in graph["nodes"] if n["kind"] == "doc"}
        self.assertEqual(titles["01"], "测试A")
        self.assertEqual(titles["02"], "测试B")

    def test_parent_is_recorded_as_task_link(self):
        self.run_cli("new", "task", "--section", "perf", "--title", "父任务")
        self.run_cli("new", "detail", "--parent", "01", "--title", "计划")
        text = (self.dir / ".w1mer" / "detail" / "01.md").read_text()
        self.assertIn("task: 01", text)
        self.run_cli("new", "review", "--parent", "01", "--title", "复核")
        # 0.5.x writes task-side slots into the task directory; the frozen
        # Python reference still writes the legacy series file with `task:`.
        task_review = self.dir / ".w1mer" / "tasks" / "01" / "review.md"
        legacy_review = self.dir / ".w1mer" / "review" / "R_01.md"
        if task_review.exists():
            self.assertIn("## 判定", task_review.read_text())
            self.assertFalse(legacy_review.exists())
        else:
            self.assertIn("task: 01", legacy_review.read_text())

    def test_adopt_legacy_document(self):
        legacy = self.dir / ".w1mer" / "detail" / "explore" / "231_14_card.md"
        legacy.parent.mkdir(parents=True)
        legacy.write_text("# 231.14 设计定稿\n\ncontent\n")
        out = self.run_cli("adopt", "detail", str(legacy), "--task", "231.14")
        # The id is derived from the filename prefix (`231`), not a new seq.
        self.assertIn("id=231", out.stdout)
        self.assertFalse(legacy.exists())
        adopted = self.dir / ".w1mer" / "detail" / "231.md"
        self.assertTrue(adopted.exists())
        text = adopted.read_text()
        self.assertIn("id: 231", text)
        self.assertIn("task: 231.14", text)
        graph = json.loads((self.dir / ".w1mer" / "doc_graph.json").read_text())
        doc_ids = {n["id"] for n in graph["nodes"] if n["kind"] == "doc"}
        self.assertIn("231", doc_ids)

    def test_adopt_dry_run_changes_nothing(self):
        legacy = self.dir / ".w1mer" / "detail" / "card.md"
        legacy.parent.mkdir(parents=True, exist_ok=True)
        legacy.write_text("# card\n")
        out = self.run_cli("adopt", "detail", str(legacy), "--dry-run")
        self.assertIn("would adopt", out.stdout)
        self.assertTrue(legacy.exists())
        self.assertFalse((self.dir / ".w1mer" / "detail" / "01.md").exists())

    def test_fixer_can_recover_a_main_batch(self):
        self.run_cli("batch-start", "01", "--type", "main")
        self.run_cli("role-join", "01", "explorer")
        self.run_cli("role-join", "01", "fixer")
        out = self.run_cli("batch-end", "01")
        self.assertIn("warning:", out.stderr)
        entry = self.state()["tasks"]["01"]
        self.assertEqual(entry["delivered_by"], "fixer")
        self.assertIn("implementer", entry["missing_roles"])
        self.assertTrue(entry["roles"]["fixer"]["joined"])

    def test_doctor_reports_legacy_drift_without_failing(self):
        detail = self.dir / ".w1mer" / "detail"
        detail.mkdir(parents=True, exist_ok=True)
        (detail / "a.md").write_text("---\nid: 01\ntitle: a\nstate: active\n---\n")
        (detail / "b.md").write_text("---\nid: 01\ntitle: b\nstate: active\n---\n")
        out = self.run_cli("doctor", check=False)
        self.assertEqual(out.returncode, 0)
        self.assertIn("duplicate id 01", out.stdout)
        self.assertIn("0 error(s)", out.stdout)


if __name__ == "__main__":
    unittest.main()
