#!/usr/bin/env python3
"""Check: every command a role doc instructs is permitted for that role.

Single source of truth: `w1mer/roles/*.md` and `w1mer/references/*.md` say
what each role runs; `w1mer/hosts/opencode/agent/*.md` encode the ordered
permission rules (last matching rule wins). This script extracts the
backticked commands from the docs, evaluates them against each loading
role's shell rules, and reports commands that EVERY role able to load the
doc has denied — the drift that makes an agent stall mid-batch (the
failure mode that motivated the check: a role doc instructing a command
the permission set denies).

Matching is coarse on purpose: the command's tokens up to the first
`<placeholder>`, matched against the rule resources as globs (`*` = any
text). Shell syntax is not parsed. Blocks containing prohibition markers
("forbidden", "must not", ...) are forbidden lists by design and skipped.

Known boundary: consumer projects' own skill docs (e.g. an OxideJs
`oxide-orient`) live outside this repo and are not covered. Only the
opencode host files carry permission rules — the claude-code/codex copies
have no `permissions:` block, so they contribute nothing here.
"""

import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
W1MER = ROOT / "w1mer"

# Units with these markers are prohibition statements, not instructions.
# "never" is deliberately absent: prose uses it descriptively ("builds never
# interleave"), and the marker only gates the sentence that contains it.
FORBIDDEN_MARKERS = ("forbid", "deny", "denied", "must not", "do not", "don't", "refuse")

# Fenced blocks with these languages hold commands, one per line.
SHELL_FENCES = ("sh", "bash", "shell", "console")

# `w1mer cargo <args>` is a passthrough, so the literal form says nothing
# about its expansions; evaluate the common cargo subcommands too.
CARGO_SUBCOMMANDS = (
    "build", "check", "test", "nextest", "clippy", "fmt",
    "run", "bench", "doc", "metadata",
)


def parse_permissions(agent_md: Path) -> list[tuple[str, str]]:
    """Ordered (resource, effect) shell rules from the agent frontmatter."""
    rules: list[tuple[str, str]] = []
    action = resource = None
    in_perms = False
    for line in agent_md.read_text(encoding="utf-8").splitlines():
        raw = line.strip()
        if raw == "---":
            if in_perms:
                break
            continue
        # Rule fields are list items: `- action: shell`, `resource: ...`.
        stripped = raw[2:].strip() if raw.startswith("- ") else raw
        if stripped.startswith("permissions:"):
            in_perms = True
        elif in_perms and not stripped.startswith("#"):
            if stripped.startswith("action:"):
                action = stripped.split(":", 1)[1].strip()
                resource = None
            elif stripped.startswith("resource:"):
                resource = stripped.split(":", 1)[1].strip().strip('"')
            elif stripped.startswith("effect:") and resource is not None:
                if action == "shell":
                    rules.append((resource, stripped.split(":", 1)[1].strip()))
                resource = None
    return rules


def glob_to_re(pattern: str) -> re.Pattern:
    parts = []
    for ch in pattern:
        if ch == "*":
            parts.append(".*")
        elif ch == "?":
            parts.append(".")
        else:
            parts.append(re.escape(ch))
    return re.compile("^" + "".join(parts) + "$", re.DOTALL)


def last_effect(cmd: str, rules: list[tuple[re.Pattern, str]]) -> str | None:
    """Last matching rule wins, mirroring the OpenCode permission order."""
    effect = None
    for compiled, eff in rules:
        if compiled.match(cmd):
            effect = eff
    return effect


def loading_roles(doc: Path, all_roles: list[str]) -> list[str]:
    # A role prompt is loaded by its role only; a shared reference by every role.
    return [doc.stem] if doc.parent.name == "roles" else all_roles


def normalize(raw: str) -> str:
    """One command candidate: collapse whitespace, drop placeholders,
    trailing comments and bracketed option groups. At least two tokens and
    a command-like first token, so prose words and paths stay out."""
    cmd = " ".join(raw.split())
    cmd = cmd.split("<", 1)[0].rstrip()
    cmd = re.split(r"\s+#", cmd)[0].rstrip()
    cmd = re.sub(r"\s+\[[^\]]*\][^\s]*$", "", cmd).rstrip()
    tokens = cmd.split(" ")
    if len(tokens) < 2 or not re.fullmatch(r"[A-Za-z][A-Za-z0-9_.+-]*", tokens[0]):
        return ""
    return cmd


def extract_commands(text: str) -> list[str]:
    out: set[str] = set()
    # Split fenced blocks from prose; a shell fence's lines are commands,
    # other fences (diagrams, data) are skipped.
    prose: list[str] = []
    fences: list[list[str]] = []
    cur: list[str] | None = None
    lang = ""
    for line in text.splitlines():
        m = re.match(r"^```(\w*)\s*$", line.strip())
        if m:
            if cur is not None:
                fences.append([lang] + cur)
                cur = None
            else:
                lang = m.group(1).lower()
                cur = []
            continue
        if cur is not None:
            cur.append(line)
        else:
            prose.append(line)
    if cur is not None:
        fences.append([lang] + cur)

    body = "\n".join(prose)
    # Units for the prohibition check: bullets, then sentences within them.
    # A "forbidden" marker gates only its own sentence, not the whole bullet.
    for unit in re.split(r"\n(?=- )|\n\s*\n", body):
        for sentence in re.split(r"(?<=[.!?])\s+", unit):
            if any(marker in sentence.lower() for marker in FORBIDDEN_MARKERS):
                continue
            for span in re.findall(r"`([^`]+)`", sentence):
                cmd = normalize(span)
                if cmd:
                    out.add(cmd)
    for fence in fences:
        if fence[0] not in SHELL_FENCES:
            continue
        for line in fence[1:]:
            cmd = normalize(line)
            if cmd:
                out.add(cmd)
    return sorted(out)


def main() -> int:
    all_roles = sorted(p.stem for p in (W1MER / "roles").glob("*.md"))
    rules: dict[str, list[tuple[re.Pattern, str]]] = {}
    for role in all_roles:
        agent = W1MER / "hosts/opencode/agent" / f"{role}.md"
        if not agent.exists():
            print(f"missing host agent file: {agent}", file=sys.stderr)
            return 1
        rules[role] = [(glob_to_re(res), eff) for res, eff in parse_permissions(agent)]

    docs = sorted((W1MER / "roles").glob("*.md")) + sorted((W1MER / "references").glob("*.md"))
    findings: list[str] = []
    for doc in docs:
        roles = loading_roles(doc, all_roles)
        cmds = extract_commands(doc.read_text(encoding="utf-8"))
        if "w1mer cargo" in cmds:
            cmds = cmds + [f"w1mer cargo {s}" for s in CARGO_SUBCOMMANDS]
        for cmd in cmds:
            blocked = [r for r in roles if last_effect(cmd, rules[r]) == "deny"]
            if len(blocked) == len(roles):
                findings.append(f"{doc.relative_to(ROOT)}: {cmd} (denied by: {', '.join(blocked)})")

    if findings:
        print("commands blocked for every loading role:")
        for f in findings:
            print(f"  {f}")
        return 1
    print(f"ok: {len(docs)} doc(s), every instructed command permitted")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())