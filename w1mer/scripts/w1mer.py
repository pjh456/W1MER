#!/usr/bin/env python3
"""w1mer — metadata-driven archive CLI (frozen reference implementation).

The shipped CLI is the Rust binary in `cli/`. This single-file stdlib-only
script is kept for historical comparison and as the black-box parity harness;
it does not track newer commands (`next`, `gate`, `commits`, `archive`,
`delta`, `require`, ...).

Operates the .w1mer/ planning archive defined by
the .w1mer/schema.yaml type registry. Content files are the source of truth;
INDEX files are build artifacts (single-direction sync).

Commands:
  init                    scaffold .w1mer/ from templates (incl. schema.yaml)
  install                 install host agents + CLI launcher (--host, --link)
  batch-start <task>      record the batch boundary commit (gates completeness)
  batch-end <task>        explicitly close the current task (end = HEAD)
  ensure <task>           idempotently make this task current (subagent startup)
  role-join <task> <role> mark a role as launched (subagent startup)
  show <task>             show a task's committed diff (base..end) / a file
  status                  show current batch state + completeness
  new <type> [args]       create an entry (auto-increments the id)
  adopt <type> <path>     adopt a hand-written doc into a type's series
  doctor                  check archive/install health (read-only)
  set <type> <id> --state <state>   update an entry's state
  list [--type <type>]    list entries (task default: todo+issue; --all /
                                    --todo/--done/--issue/--reviewed to filter)
  defer <id>              increment a task row's defer counter (it was skipped)
  re-rank                 re-sort ROADMAP sections by (defer desc, id asc)
  sync [--apply]          compact CHANGES.md deltas into per-module codebase docs
  build                   regenerate all INDEX files
"""

import argparse
import contextlib
import datetime
import json
import os
import re
import shlex
import shutil
import stat
import subprocess
import sys
import tempfile
from pathlib import Path

SKILL_ROOT = Path(__file__).resolve().parent.parent
TEMPLATES = SKILL_ROOT / "templates"
CONFIG_NAME = "schema.yaml"
PLANNING_DIR = ".w1mer"

HOSTS = {
    "opencode": {
        "agents": SKILL_ROOT / "hosts" / "opencode" / "agent",
        "dest": Path.home() / ".config" / "opencode" / "agents",
    },
    "claude-code": {
        "agents": SKILL_ROOT / "hosts" / "claude-code" / "agents",
        "dest": Path.home() / ".claude" / "agents",
    },
    "codex": {
        "agents": SKILL_ROOT / "hosts" / "codex" / "agents",
        "dest": Path.home() / ".codex" / "agents",
    },
}

# ---------------------------------------------------------------------------
# minimal YAML subset (key: value, nested 2-space blocks, dash lists, # comments)
# ---------------------------------------------------------------------------


def parse_yaml(text):
    root = {}
    stack = []  # (indent, dict)
    for raw in text.splitlines():
        line = raw.split("#", 1)[0].rstrip()
        if not line.strip():
            continue
        indent = len(line) - len(line.lstrip())
        line = line.strip()
        while stack and stack[-1][0] >= indent:
            stack.pop()
        container = stack[-1][1] if stack else root
        if line.startswith("- "):
            raise ValueError("top-level dash lists not supported")
        if ": " in line:
            key, _, value = line.partition(": ")
            value = value.strip()
            if value.startswith("[") and value.endswith("]"):
                value = [v.strip().strip("\"'") for v in value[1:-1].split(",") if v.strip()]
            elif value:
                value = value.strip("\"'")
                if value == "true":
                    value = True
                elif value == "false":
                    value = False
            container[key] = value
        elif line.endswith(":"):
            key = line[:-1].strip()
            child = {}
            container[key] = child
            stack.append((indent, child))
        else:
            raise ValueError(f"cannot parse line: {raw!r}")
    return root


def load_config(cwd):
    path = Path(cwd) / PLANNING_DIR / CONFIG_NAME
    if not path.exists():
        sys.exit(f"error: {PLANNING_DIR}/{CONFIG_NAME} not found (run 'w1mer init' first)")
    return parse_yaml(path.read_text(encoding="utf-8"))


def get_type(cfg, name):
    types = cfg.get("types", {})
    if name not in types:
        sys.exit(f"error: unknown type '{name}'. Known: {', '.join(types)}")
    return types[name]


# ---------------------------------------------------------------------------
# defaults (schema.yaml 'defaults' block)
# ---------------------------------------------------------------------------
#
# CLI default behaviors: flags pre-set for a subcommand. Precedence:
#   command line  >  schema.yaml defaults  >  intrinsic default
# A defaultable flag uses argparse default=None as a "not given" sentinel;
# apply_defaults resolves it once, after parsing.


DEFAULTABLE = {
    "set": {"register_if_missing": False, "section": None},
    "new": {"section": None, "state": None},
}


def apply_defaults(args, cfg):
    cfgd = cfg.get("defaults", {}).get(args.cmd, {})
    for flag, intrinsic in DEFAULTABLE.get(args.cmd, {}).items():
        if getattr(args, flag, None) is None:
            setattr(args, flag, cfgd.get(flag, intrinsic))


# ---------------------------------------------------------------------------
# frontmatter
# ---------------------------------------------------------------------------


def read_frontmatter(path):
    text = path.read_text(encoding="utf-8")
    m = re.match(r"^---\n(.*?)\n---\n?", text, re.S)
    if not m:
        return {}, text
    meta = {}
    for line in m.group(1).splitlines():
        if ": " in line:
            k, _, v = line.partition(": ")
            meta[k.strip()] = v.strip()
    return meta, text[m.end():]


def write_frontmatter(path, meta, body):
    fm = "---\n" + "".join(f"{k}: {v}\n" for k, v in meta.items()) + "---\n"
    path.write_text(fm + body, encoding="utf-8")


# ---------------------------------------------------------------------------
# table cells (Markdown rows)
# ---------------------------------------------------------------------------


def esc_cell(s):
    """Escape a value for a Markdown table cell: '\\' -> '\\\\', '|' -> '\\|'."""
    return s.replace("\\", "\\\\").replace("|", "\\|")


def split_cells(s):
    """Split a table row's inner text on unescaped '|' and unescape the cells.

    Inverse of joining esc_cell()ed values with ' | '.
    """
    cells, cur, i, n = [], [], 0, len(s)
    while i < n:
        c = s[i]
        if c == "\\" and i + 1 < n and s[i + 1] in "|\\":
            cur.append("|" if s[i + 1] == "|" else "\\")
            i += 2
            continue
        if c == "|":
            cells.append("".join(cur))
            cur = []
            i += 1
            continue
        cur.append(c)
        i += 1
    cells.append("".join(cur))
    return cells


# ---------------------------------------------------------------------------
# ids
# ---------------------------------------------------------------------------


def next_id(tdef, parent=None, domain=None, existing=()):
    """Compute the next id for a type.

    parent    → derived id (R_{roadmap} style: dots become underscores)
    domain    → substituted into {domain} placeholders (perf)
    existing  → iterable of existing ids, for {seq:N} auto-increment
    """
    pattern = tdef.get("id", "")
    # `{roadmap}` is a derived id: only patterns that actually contain it may
    # consume `--parent`. A sequence type (detail/perf/bug) must ignore
    # `--parent` and fall through to `{seq:N}`; otherwise the placeholder would
    # be returned literally and every later call collides on that string.
    if parent is not None and "{roadmap}" in pattern:
        return pattern.replace("{roadmap}", str(parent).replace(".", "_"))
    if domain is not None:
        pattern = pattern.replace("{domain}", domain)
    m = re.search(r"\{seq:(\d+)\}", pattern)
    if m:
        width = int(m.group(1))
        prefix = pattern[: m.start()]
        suffix = pattern[m.end():]
        # Only ids that match this type's canonical shape may occupy a
        # sequence number. Legacy hand-written names (dotted task ids,
        # unexpanded `{seq:02}`, free-form files) are not canonical ids.
        rx = re.compile(rf"^{re.escape(prefix)}(\d+){re.escape(suffix)}$")
        nums = []
        for e in existing:
            hit = rx.match(str(e))
            if hit:
                nums.append(int(hit.group(1)))
        n = max(nums) + 1 if nums else 1
        return prefix + str(n).zfill(width) + suffix
    return pattern


def task_existing_ids(text):
    """Collect existing task ids from ROADMAP rows: | 05 |, | 05.1 |, ..."""
    return re.findall(r"^\| (\d+(?:\.\d+)*) ", text, re.M)


# ---------------------------------------------------------------------------
# templates
# ---------------------------------------------------------------------------

BODY_TEMPLATES = {
    "review": "# Review {id}\n\nStatus: {state}\n\n## Conclusion\n\n(one paragraph)\n\n## Findings\n\n- \n",
    "bug": "# Bug {id}\n\nStatus: {state}\n\n## Symptom\n\n(what fails / error message)\n\n## Root cause\n\n(diagnosis)\n\n## Fix\n\n(approach)\n",
    "detail": "# Detail {id}\n\nStatus: {state}\n\n(body)\n",
    "perf": "# PERF {id}\n\nStatus: {state}\n\n## Bottleneck\n\n## Approach\n\n## Expected value\n\n",
}


# ---------------------------------------------------------------------------
# state (STATE.json) — batch ledger + role liveness
# ---------------------------------------------------------------------------
#
# Single source of truth for execution state (commits, roles, timing), kept
# separate from the planning docs (ROADMAP.md). Machine-maintained: agents
# only touch it through the CLI, never by hand.
#
#   .w1mer/STATE.json  the state
#   .w1mer/.lock       advisory lock (flock) serializing read-modify-write
#
# Concurrency model:
#   - writes hold the lock across the whole load -> modify -> save cycle
#   - save is temp-file + os.replace (atomic on POSIX), so a reader never sees
#     a torn file; pure reads therefore need no lock
#   - base/end are first-write-wins: once non-null they are never rewritten,
#     which is what makes re-running a command idempotent ("do it for the
#     main agent, but don't duplicate")

STATE_NAME = "STATE.json"
LOCK_NAME = ".lock"
EXPECTED_ROLES = {
    "main": ["reviewer", "implementer", "explorer"],
    "sub": ["reviewer", "fixer"],
}


def missing_roles(entry):
    """Expected roles for a task entry that have not joined (derived, not stored)."""
    expected = EXPECTED_ROLES.get(entry.get("type", "main"), [])
    return [r for r in expected if not entry.get("roles", {}).get(r, {}).get("joined")]


def annotate_delivery(entry):
    """Record how a main batch was actually delivered.

    A main batch may legitimately finish through recovery: the implementer
    drops out, a fixer completes the work, and the batch closes. That is not
    an error, but the ledger must say so. Returns a warning string when the
    batch is incomplete or fixer-delivered; never blocks.
    """
    if entry.get("type", "main") != "main":
        return None
    joined = entry.get("roles", {})
    fixer = joined.get("fixer", {}).get("joined")
    missing = missing_roles(entry)
    if fixer and missing:
        entry["delivered_by"] = "fixer"
        entry["missing_roles"] = missing
        return f"main batch delivered by fixer (missing roles: {', '.join(missing)})"
    if fixer:
        entry["also_joined"] = "fixer"
        return None
    if missing:
        entry["delivered_by"] = "incomplete"
        return f"main batch closed INCOMPLETE (missing roles: {', '.join(missing)})"
    return None



def state_path(cwd):
    return Path(cwd) / ".w1mer" / STATE_NAME


def lock_path(cwd):
    return Path(cwd) / ".w1mer" / LOCK_NAME


def now_iso():
    return datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def empty_state():
    return {"version": 1, "updated": None, "current": None, "tasks": {}}


def load_state(cwd):
    p = state_path(cwd)
    if not p.exists():
        return empty_state()
    try:
        return json.loads(p.read_text(encoding="utf-8"))
    except (json.JSONDecodeError, OSError) as e:
        sys.exit(f"error: {p} is unreadable/corrupt ({e}); remove it and re-run")


@contextlib.contextmanager
def locked(cwd):
    """Hold an exclusive advisory lock for the duration of a state mutation."""
    try:
        import fcntl
    except ImportError:  # non-POSIX: best-effort, no lock
        yield
        return
    lp = lock_path(cwd)
    lp.parent.mkdir(parents=True, exist_ok=True)
    with open(lp, "w") as fh:
        fcntl.flock(fh, fcntl.LOCK_EX)
        try:
            yield
        finally:
            fcntl.flock(fh, fcntl.LOCK_UN)


def save_state(cwd, state):
    """Write state atomically (temp + rename). Caller must hold locked()."""
    state["updated"] = now_iso()
    p = state_path(cwd)
    p.parent.mkdir(parents=True, exist_ok=True)
    fd, tmp = tempfile.mkstemp(dir=str(p.parent), prefix=".STATE.", suffix=".tmp")
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as fh:
            json.dump(state, fh, ensure_ascii=False, indent=2)
            fh.write("\n")
        os.replace(tmp, p)
    except BaseException:
        with contextlib.suppress(OSError):
            os.unlink(tmp)
        raise


def git_head(cwd):
    try:
        out = subprocess.run(["git", "rev-parse", "HEAD"], cwd=cwd,
                             capture_output=True, text=True, check=True)
    except (subprocess.CalledProcessError, FileNotFoundError) as e:
        sys.exit(f"error: not a git repo (git rev-parse HEAD failed): {e}")
    return out.stdout.strip()


def task_entry(ttype):
    """Fresh entry for a task, with all expected roles un-joined."""
    return {
        "type": ttype,
        "base": None,
        "end": None,
        "roles": {r: {"joined": False, "at": None} for r in EXPECTED_ROLES[ttype]},
        "started": now_iso(),
        "ended": None,
    }


# ---------------------------------------------------------------------------
# commands
# ---------------------------------------------------------------------------


def cmd_init(cwd):
    dst = Path(cwd) / PLANNING_DIR
    if dst.exists() and any(dst.iterdir()):
        sys.exit(f"error: {PLANNING_DIR}/ already exists and is not empty")
    dst.mkdir(parents=True, exist_ok=True)
    src = TEMPLATES / "w1mer"
    shutil.copytree(src, dst, dirs_exist_ok=True)
    shutil.copy(TEMPLATES / CONFIG_NAME, dst / CONFIG_NAME)
    print(f"scaffolded {PLANNING_DIR}/ from templates (incl. {CONFIG_NAME})")


def pick_bin_dir():
    """First writable dir on PATH, preferring ~/.local/bin, then ~/.opencode/bin."""
    path_dirs = [Path(p) for p in os.environ.get("PATH", "").split(os.pathsep) if p]
    if os.name != "nt":
        for candidate in (Path.home() / ".local" / "bin", Path.home() / ".opencode" / "bin"):
            if candidate in path_dirs and candidate.is_dir() and os.access(candidate, os.W_OK):
                return candidate
    for d in path_dirs:
        if d.is_dir() and os.access(d, os.W_OK):
            return d
    return None


def install_cli(bin_dir, link=False):
    is_windows = os.name == "nt"
    name = "w1mer.bat" if is_windows else "w1mer"
    dst = bin_dir / name
    src = SKILL_ROOT / "scripts" / "w1mer.py"
    if link and not is_windows:
        src.chmod(src.stat().st_mode | stat.S_IEXEC)
        try:
            dst.unlink(missing_ok=True)
            dst.symlink_to(src)
            print(f"linked CLI -> {dst}")
            return True
        except OSError as e:
            print(f"warning: symlink failed ({e}); falling back to launcher")
    if is_windows:
        launcher = (
            "@echo off\r\n"
            f'python "{src}" %*\r\n'
            "exit /b %ERRORLEVEL%\r\n"
        )
    else:
        launcher = (
            "#!/bin/sh\n"
            f"exec python3 {shlex.quote(str(src))} \"$@\"\n"
        )
    try:
        dst.unlink(missing_ok=True)
    except OSError:
        pass
    dst.write_text(launcher, encoding="utf-8")
    if not is_windows:
        dst.chmod(dst.stat().st_mode | stat.S_IEXEC)
    print(f"installed launcher -> {dst}")
    return True


def cmd_install(args):
    host = args.host
    hosts = [host] if host != "all" else list(HOSTS)
    for h in hosts:
        if h not in HOSTS:
            sys.exit(f"error: unknown host '{h}'. Known: {', '.join(HOSTS)} or 'all'")
    if args.list_only:
        for h in hosts:
            spec = HOSTS[h]
            print(f"[{h}] {spec['dest']} <- {spec['agents']}")
        if not args.no_cli:
            print(f"[cli] {pick_bin_dir() or 'NO WRITABLE PATH DIR'} <- {SKILL_ROOT / 'scripts' / 'w1mer.py'}")
        return
    for h in hosts:
        spec = HOSTS[h]
        src, dest = spec["agents"], spec["dest"]
        if not src.is_dir():
            print(f"warning: no agent definitions at {src}")
            continue
        dest.mkdir(parents=True, exist_ok=True)
        n = 0
        for f in sorted(list(src.glob("*.md")) + list(src.glob("*.toml"))):
            shutil.copy2(f, dest / f.name)
            n += 1
        print(f"installed {n} agent(s) -> {dest}")
    if not args.no_cli:
        bin_dir = Path(args.bin_dir) if args.bin_dir else pick_bin_dir()
        if bin_dir is None:
            print("warning: no writable directory on PATH; run with --bin-dir <dir>")
        else:
            install_cli(bin_dir, link=args.link)


def _start_task(state, task, ttype, head, gate):
    """Shared core of batch-start / ensure: close the previous task, open this
    one, set current. Returns (ok, msg); ok=False means the completeness gate
    blocked (msg is the reason). The gate is the only difference between the
    two commands — ensure defers it to the main agent's next batch-start."""
    tasks = state["tasks"]
    prev = state.get("current")
    if prev and prev != task and prev in tasks:
        if tasks[prev].get("end") is None:
            tasks[prev]["end"] = head
            tasks[prev]["ended"] = now_iso()
            annotate_delivery(tasks[prev])
        if gate:
            missing = missing_roles(tasks[prev])
            if missing and not task.startswith(prev + "."):
                return False, (f"previous task {prev} INCOMPLETE (missing roles: "
                               f"{', '.join(missing)}); repair it via sub-batch "
                               f"{prev}.1 before starting {task}")
    if task in tasks:
        entry = tasks[task]
        if entry.get("base") is None:
            entry["base"] = head
    else:
        tasks[task] = task_entry(ttype)
        tasks[task]["base"] = head
    state["current"] = task
    return True, None


def cmd_batch_start(cwd, args):
    """Record the batch boundary: close the previous task, open the current one.

    Idempotent (first-write-wins on base/role-joins). Completeness gate:
    leaving a task requires all its expected roles to have joined, EXCEPT when
    the new task is a sub-id of it (05 -> 05.1) — the repair sub-batch, which
    exists precisely because the parent is incomplete."""
    ttype = args.type
    head = git_head(cwd)
    with locked(cwd):
        state = load_state(cwd)
        ok, msg = _start_task(state, args.task, ttype, head, gate=True)
        save_state(cwd, state)
        if not ok:
            sys.exit(f"error: {msg}")
    print(f"batch-start {args.task}  base={head[:7]}  type={ttype}")


def cmd_ensure(cwd, args):
    """Idempotent 'make this task the current, in-progress task'.

    This is what a subagent runs on startup: if the main agent already ran
    batch-start it is a no-op; if the main agent was compacted and never ran
    it, this does it on the main agent's behalf. No completeness gate — a
    subagent joining its own task is not 'moving on', so the gate (which
    guards the main agent's progress) is deferred to the next batch-start."""
    ttype = args.type
    head = git_head(cwd)
    with locked(cwd):
        state = load_state(cwd)
        _start_task(state, args.task, ttype, head, gate=False)
        save_state(cwd, state)
    print(f"ensure {args.task}  base={head[:7]}  type={ttype}")


def cmd_batch_end(cwd, args):
    """Explicitly close the current task: end = HEAD. First-write-wins."""
    head = git_head(cwd)
    with locked(cwd):
        state = load_state(cwd)
        if state.get("current") != args.task:
            sys.exit(f"error: task {args.task} is not the current task (current: {state.get('current')})")
        entry = state["tasks"].get(args.task)
        if entry is None:
            sys.exit(f"error: task {args.task} not in STATE.json")
        if entry.get("end") is not None:
            print(f"task {args.task} already closed (no-op)")
            return
        entry["end"] = head
        entry["ended"] = now_iso()
        warning = annotate_delivery(entry)
        save_state(cwd, state)
    print(f"batch-end {args.task}  end={head[:7]}")
    if warning:
        print(f"warning: {warning}", file=sys.stderr)


def cmd_role_join(cwd, args):
    """Mark a role as launched for the current task (subagent startup ritual).

    Idempotent: re-joining keeps the original 'at' timestamp (first-write-wins),
    so 'at' stays the true first-join time."""
    with locked(cwd):
        state = load_state(cwd)
        entry = state["tasks"].get(args.task)
        if entry is None:
            sys.exit(f"error: task {args.task} not in STATE.json (run 'batch-start' or 'ensure' first)")
        expected = EXPECTED_ROLES.get(entry.get("type", "main"), [])
        # A main batch may be closed by a fixer after the implementer drops
        # out. Allow that recovery role to register instead of hard-failing
        # the resume path; batch-end records `delivered_by: fixer`.
        recovery = entry.get("type", "main") == "main" and args.role == "fixer"
        if args.role not in expected and not recovery:
            sys.exit(f"error: role '{args.role}' not expected for {entry['type']} batch (expected: {', '.join(expected)})")
        if entry.get("end") is not None:
            sys.exit(f"error: task {args.task} already closed (end set); late join is a protocol violation")
        info = entry["roles"].setdefault(args.role, {"joined": False, "at": None})
        if info["joined"]:
            print(f"role {args.role} already joined for {args.task} (no-op)")
            return
        info["joined"] = True
        info["at"] = now_iso()
        save_state(cwd, state)
    print(f"role {args.role} joined for {args.task}")


def cmd_show(cwd, cfg, args):
    """Show a task's committed work: the cumulative diff base..end, a --stat
    summary, or a single file's content at an endpoint (--file).

    The diff is the net change of every commit in the batch (git diff over a
    range, not concatenated git show), with the planning dir excluded so the
    review diff is code-only. --file reads from the git object, never the
    working tree, so it is unaffected by the implementer's in-flight edits."""
    state = load_state(cwd)
    entry = state["tasks"].get(args.task)
    if entry is None:
        sys.exit(f"error: task {args.task} not in STATE.json")
    base, end = entry.get("base"), entry.get("end")
    if not base:
        sys.exit(f"error: task {args.task} has no base (run batch-start/ensure first)")

    if args.file:
        commit = end if args.at == "end" else base
        if not commit:
            sys.exit(f"error: task {args.task} has no {args.at} commit (in progress?)")
        out = subprocess.run(["git", "show", f"{commit}:{args.file}"],
                             cwd=cwd, capture_output=True, text=True)
        if out.returncode != 0:
            sys.exit(f"error: {out.stderr.strip()}")
        sys.stdout.write(out.stdout)
        return

    if end is None:
        sys.exit(f"error: task {args.task} is in progress (end not set); nothing to show")
    exclude = PLANNING_DIR
    argv = ["git", "diff"]
    if args.stat:
        argv.append("--stat")
    argv += [f"{base}..{end}", "--", ".", f":!{exclude}"]
    out = subprocess.run(argv, cwd=cwd, capture_output=True, text=True)
    if out.stdout:
        sys.stdout.write(out.stdout)
    if out.returncode != 0:
        sys.stderr.write(out.stderr)
        sys.exit(out.returncode)
    if not out.stdout.strip():
        print(f"(no changes in {base[:7]}..{end[:7]} outside {exclude})")


def cmd_status(cwd, args):
    """Show the current batch state and its derived completeness."""
    state = load_state(cwd)
    cur = state.get("current")
    if not cur:
        print("no active batch (STATE.json empty)")
        return
    entry = state["tasks"].get(cur)
    if not entry:
        print(f"current={cur} but no record in STATE.json")
        return
    ttype = entry.get("type", "main")
    expected = EXPECTED_ROLES.get(ttype, [])
    print(f"current: {cur}  (type={ttype})")
    print(f"  base: {entry.get('base') or '-'}")
    print(f"  end:  {entry.get('end') or '-'}")
    for r in expected:
        info = entry.get("roles", {}).get(r, {})
        mark = "ok     " if info.get("joined") else "MISSING"
        print(f"  role {r:<12} {mark}  {info.get('at') or ''}")
    extra = [r for r, i in entry.get("roles", {}).items()
             if r not in expected and i.get("joined")]
    for r in extra:
        print(f"  role {r:<12} recovery  {entry['roles'][r].get('at') or ''}")
    if entry.get("delivered_by"):
        print(f"  delivered_by: {entry['delivered_by']}"
              + (f"  (missing: {', '.join(entry.get('missing_roles', []))})"
                 if entry.get("missing_roles") else ""))
    missing = missing_roles(entry)
    if entry.get("end") is None:
        print("  status: IN PROGRESS (end not set)")
    elif missing:
        print(f"  status: INCOMPLETE (missing roles: {', '.join(missing)})")
    else:
        print("  status: COMPLETE")


def collect_files(tdef, cfg):
    """Return dict {id: path} for all content files of a type (excluding INDEX)."""
    root = Path.cwd() / PLANNING_DIR
    d = root / tdef["dir"]
    out = {}
    if not d.exists():
        return out
    for p in sorted(d.glob("*.md")):
        if p.name in ("INDEX.md", "CHANGES.md") or p.name.startswith("."):
            continue
        meta, _ = read_frontmatter(p)
        if "id" in meta:
            out[meta["id"]] = p
    return out


def slugify(title):
    # \w keeps unicode letters (incl. CJK) so Chinese titles survive
    s = re.sub(r"[^\w]+", "_", title).strip("_").lower()
    return s or "untitled"


def cmd_new(cwd, cfg, args):
    tdef = get_type(cfg, args.type)
    files = collect_files(tdef, cfg)
    if args.type == "task":
        add_roadmap_task(cwd, args)
        return
    states = tdef.get("states", [])
    state = args.state or (states[0] if states else "todo")
    if states and state not in states:
        sys.exit(f"error: state '{state}' not in {states}")
    existing = set(files) | set(tdef.get("static", []))
    nid = next_id(tdef, parent=args.parent, domain=args.domain, existing=existing)
    if "{" in nid:
        sys.exit(f"error: id template {tdef.get('id')!r} did not resolve to an id "
                 f"(resolved: {nid!r})")
    if nid in files:
        sys.exit(f"error: id {nid} already exists")
    meta = {"id": nid, "title": args.title or f"{args.type} {nid}", "state": state}
    if args.parent:
        # Keep the link even for sequence types (detail/perf), where the id is
        # not derived from the parent: it fills the `task` index column and
        # makes the document traceable back to its roadmap task.
        meta["task"] = str(args.parent)
    if args.domain:
        meta["domain"] = args.domain
    # build file name
    slug = args.slug or slugify(args.title or nid)
    fname = tdef["file"].replace("{id}", nid).replace("{slug}", slug)
    d = Path(cwd) / PLANNING_DIR / tdef["dir"]
    d.mkdir(parents=True, exist_ok=True)
    path = d / fname
    body = BODY_TEMPLATES.get(args.type, "# {id}\n\n").format(id=nid, state=state, title=meta["title"])
    write_frontmatter(path, meta, body)
    rel = path.resolve().relative_to(Path(cwd).resolve())
    print(f"created {rel}  (id={nid})")


def cmd_adopt(cwd, cfg, args):
    """Adopt a hand-written document into a type's canonical series.

    Assigns the next sequence id, moves/renames the file into the type
    directory, normalizes its frontmatter, and rebuilds the INDEX files.
    Non-canonical names in the source directory never block the seq scan.
    """
    tdef = get_type(cfg, args.type)
    if args.type == "task":
        sys.exit("error: adopt does not apply to task rows (use 'new task')")
    src = Path(args.path).expanduser()
    if not src.is_absolute():
        src = (Path(cwd) / src).resolve()
    if not src.is_file():
        sys.exit(f"error: not a file: {src}")
    root = (Path(cwd) / PLANNING_DIR).resolve()
    if root not in src.parents:
        sys.exit(f"error: {src} is outside {PLANNING_DIR}/; refusing to move it")
    files = collect_files(tdef, cfg)
    existing = set(files) | set(tdef.get("static", []))
    nid = next_id(tdef, domain=args.domain, existing=existing)
    if "{" in nid:
        sys.exit(f"error: id template {tdef.get('id')!r} did not resolve (resolved: {nid!r})")
    meta, body = read_frontmatter(src)
    heading = re.search(r"^#\s+(.+)$", body, re.M)
    title = args.title or meta.get("title") or (heading.group(1).strip() if heading else src.stem)
    state = args.state or meta.get("state") or (tdef.get("states") or ["active"])[0]
    states = tdef.get("states", [])
    if states and state not in states:
        sys.exit(f"error: state '{state}' not in {states}")
    meta["id"] = nid
    meta["title"] = title
    meta["state"] = state
    if args.task:
        meta["task"] = str(args.task)
    if args.domain:
        meta["domain"] = args.domain
    slug = args.slug or slugify(title)
    fname = tdef["file"].replace("{id}", nid).replace("{slug}", slug)
    dst = Path(cwd) / PLANNING_DIR / tdef["dir"] / fname
    rel_src = src.relative_to(Path(cwd).resolve())
    rel_dst = dst.relative_to(Path(cwd).resolve())
    if src == dst:
        if args.dry_run:
            print(f"would normalize {rel_src} in place  (id={nid})")
            return
        write_frontmatter(dst, meta, body)
        print(f"adopted {rel_src} in place  (id={nid})")
    else:
        if dst.exists():
            sys.exit(f"error: destination already exists: {rel_dst}")
        if args.dry_run:
            print(f"would adopt {rel_src} -> {rel_dst}  (id={nid})")
            return
        dst.parent.mkdir(parents=True, exist_ok=True)
        write_frontmatter(dst, meta, body)
        src.unlink()
        print(f"adopted {rel_src} -> {rel_dst}  (id={nid})")
    if not args.no_build:
        cmd_build(cwd, cfg)



def add_roadmap_task(cwd, args):
    road = Path(cwd) / ".w1mer" / "ROADMAP.md"
    if not road.exists():
        sys.exit("error: .w1mer/ROADMAP.md missing (run 'w1mer init')")
    text = road.read_text(encoding="utf-8")
    ids = task_existing_ids(text)
    if args.parent:
        parent = str(args.parent)
        children = [i for i in ids if i.startswith(f"{parent}.")]
        n = 1
        for c in children:
            m = re.match(rf"^{re.escape(parent)}\.(\d+)$", c)
            if m:
                n = max(n, int(m.group(1)) + 1)
        nid = f"{parent}.{n}"
    else:
        nums = [int(i.split(".")[0]) for i in ids]
        nid = f"{max(nums) + 1:02d}" if nums else "01"
    if nid in ids:
        sys.exit(f"error: task {nid} already exists")
    section = args.section or "perf"
    title = args.title or f"task {nid}"
    doc = args.doc or "—"
    insert_roadmap_row(cwd, nid, title, doc, section)
    print(f"added task {nid}: {title}  [{section}]")


def insert_row_into_section(text, nid, row, section):
    """Insert a task row into the section's contiguous row block, pre-order
    sorted. Pure text transform."""
    marker = f"<!-- w1mer:task:{section} -->"
    if marker not in text:
        sys.exit(f"error: ROADMAP.md missing marker {marker} (sections: perf/bug/feature/infra/backlog)")
    pos = text.index(marker) + len(marker)
    lines = text[pos:].split("\n")
    # skip leading blank lines after the marker
    i = 0
    while i < len(lines) and not lines[i].strip():
        i += 1
    lines = lines[i:]
    # collect contiguous task-row lines
    region_end = 0
    while region_end < len(lines) and re.match(r"^\| \d", lines[region_end]):
        region_end += 1
    task_rows = lines[:region_end]
    tail = lines[region_end:]
    task_rows.append(row)
    # pre-order sort by ID column only: (1,) < (1,1) < (1,1,1) < (1,2) < (2,)
    task_rows.sort(key=task_row_key)
    block = "\n".join(task_rows) + "\n\n" + "\n".join(tail).rstrip() + "\n"
    return text[:pos] + "\n" + block


def insert_roadmap_row(cwd, nid, title, doc, section):
    """Insert a task row with an explicit id into the section, pre-order sorted."""
    road = Path(cwd) / ".w1mer" / "ROADMAP.md"
    text = road.read_text(encoding="utf-8")
    if nid in task_existing_ids(text):
        sys.exit(f"error: task {nid} already exists")
    line = f"| {nid} | {esc_cell(title)} | {esc_cell(doc)} | todo | 0 | |"
    road.write_text(insert_row_into_section(text, nid, line, section), encoding="utf-8")


def task_row_key(row):
    """Sort key from the task row's ID column only — never doc/effect numbers."""
    m = re.match(r"^\| (\d+(?:\.\d+)*) ", row)
    return tuple(int(p) for p in m.group(1).split(".")) if m else (0,)


def find_file(tdef, cfg, nid):
    files = collect_files(tdef, cfg)
    if nid in files:
        return files[nid]
    sys.exit(f"error: {nid} not found")


def cmd_set(cwd, cfg, args):
    tdef = get_type(cfg, args.type)
    if args.type == "task":
        if not args.state and not args.effect and not args.register_if_missing and not args.section:
            sys.exit("error: provide --state, --effect, --section, and/or --register-if-missing for task rows")
        if args.state:
            states = tdef.get("states", [])
            if states and args.state not in states:
                sys.exit(f"error: state '{args.state}' not in {states}")
        set_roadmap_task(cwd, args)
        return
    if not args.state:
        sys.exit("error: --state required for non-task types")
    path = find_file(tdef, cfg, args.id)
    states = tdef.get("states", [])
    if states and args.state not in states:
        sys.exit(f"error: state '{args.state}' not in {states}")
    meta, body = read_frontmatter(path)
    meta["state"] = args.state
    write_frontmatter(path, meta, body)
    rel = path.resolve().relative_to(Path(cwd).resolve())
    print(f"{rel}: state -> {args.state}")


def set_roadmap_task(cwd, args):
    """Update a task row in ROADMAP.md: status (--state) and/or effect (--effect).
    Row format: | id | task | doc | status | effect |
    With --register-if-missing, a missing row is registered first (state todo)."""
    road = Path(cwd) / ".w1mer" / "ROADMAP.md"
    if not road.exists():
        sys.exit("error: .w1mer/ROADMAP.md missing (run 'w1mer init')")
    text = road.read_text(encoding="utf-8")
    pattern = re.compile(rf"^(\| {re.escape(str(args.id))} \|)([^\n]*?)(\|)$", re.M)
    m = pattern.search(text)
    if not m:
        if not args.register_if_missing:
            sys.exit(f"error: task {args.id} not found in ROADMAP.md")
        nid = str(args.id)
        if not re.fullmatch(r"\d+(?:\.\d+)*", nid):
            sys.exit(f"error: task id '{nid}' is not a valid hierarchical id (e.g. 05, 05.1)")
        section = args.section or "perf"
        insert_roadmap_row(cwd, nid, args.title or f"task {nid}", args.doc or "—", section)
        print(f"registered task {nid} in ROADMAP.md  [{section}]")
        text = road.read_text(encoding="utf-8")
        m = pattern.search(text)
        if not m:
            sys.exit(f"error: task {args.id} not found in ROADMAP.md")
    if args.section:
        cur = row_section(text, str(args.id))
        if cur != args.section:
            row = text[m.start():m.end()]
            end = m.end() + (1 if text[m.end():m.end() + 1] == "\n" else 0)
            text = text[: m.start()] + text[end:]
            text = insert_row_into_section(text, str(args.id), row, args.section)
            m = pattern.search(text)
            if not m:
                sys.exit(f"error: task {args.id} not found after move")
            print(f"task {args.id}: moved {cur} -> {args.section}")
    cells = [c.strip() for c in split_cells(m.group(2))]
    # cells: [task, doc, status, defer, effect?]; pad to 5
    while cells and cells[0] == "":
        cells.pop(0)
    while len(cells) < 5:
        cells.append("")
    if args.state:
        cells[2] = args.state
    if args.effect:
        cells[4] = args.effect
    new_row = fmt_row(str(args.id), cells)
    text = text[: m.start()] + new_row + text[m.end():]
    road.write_text(text, encoding="utf-8")
    print(f"task {args.id}: state={cells[2]} effect={cells[4]}")


def cmd_defer(cwd, args):
    """Increment a task row's defer counter — the orchestrator skipped an
    open task. Repeated deferrals push the task to the top of its section
    on the next `re-rank`."""
    road = Path(cwd) / PLANNING_DIR / "ROADMAP.md"
    if not road.exists():
        sys.exit("error: .w1mer/ROADMAP.md missing (run 'w1mer init')")
    text = road.read_text(encoding="utf-8")
    pattern = re.compile(rf"^(\| {re.escape(str(args.id))} \|)([^\n]*?)(\|)$", re.M)
    m = pattern.search(text)
    if not m:
        sys.exit(f"error: task {args.id} not found in ROADMAP.md")
    cells = [c.strip() for c in split_cells(m.group(2))]
    # cells: [task, doc, status, defer, effect?]
    while cells and cells[0] == "":
        cells.pop(0)
    while len(cells) < 5:
        cells.append("")
    if not re.fullmatch(r"\d*", cells[3]):
        sys.exit(f"error: task {args.id} defer cell is not a number: {cells[3]!r}")
    n = int(cells[3]) + 1
    cells[3] = str(n)
    new_row = fmt_row(str(args.id), cells)
    road.write_text(text[: m.start()] + new_row + text[m.end():], encoding="utf-8")
    print(f"task {args.id}: defer -> {n}")


def task_id_key(nid):
    return tuple(int(p) for p in str(nid).split("."))


def roadmap_sections(text):
    """Yield (section, marker_end, row_start, row_end, rows) per
    `<!-- w1mer:task:<s> -->` marker; rows = contiguous task-row lines after
    the marker (blank lines between marker and rows are skipped)."""
    out = []
    for m in re.finditer(r"<!-- w1mer:task:(\w+) -->", text):
        pos = m.end()
        lines = text[pos:].split("\n")
        i = 0
        while i < len(lines) and not lines[i].strip():
            i += 1
        region_end = i
        while region_end < len(lines) and re.match(r"^\| \d", lines[region_end]):
            region_end += 1
        out.append((m.group(1), pos, i, region_end, lines[i:region_end]))
    return out


def row_section(text, nid):
    """Section name containing the task row, or None."""
    pat = re.compile(rf"^\| {re.escape(nid)} \|")
    for section, pos, i, region_end, rows in roadmap_sections(text):
        if any(pat.match(r) for r in rows):
            return section
    return None


def row_cells(row):
    """(id, cells) from a task row; cells padded to [task, doc, status, defer, effect]."""
    m = re.match(r"^\| (\d+(?:\.\d+)*) \|(.*)\|$", row)
    if not m:
        return None, None
    nid = m.group(1)
    cells = [c.strip() for c in split_cells(m.group(2))]
    while cells and cells[0] == "":
        cells.pop(0)
    while len(cells) < 5:
        cells.append("")
    return nid, cells


def fmt_row(nid, cells):
    body = " | ".join(esc_cell(c) for c in cells)
    if cells[-1] == "":
        body = body[:-3]
    return f"| {nid} | {body} |"


def re_rank_roadmap(text):
    """Re-sort each section: open rows (todo/issue) by (defer desc, id asc);
    closed rows (done/reviewed) sink below them, id asc, defer reset to 0.
    Returns (new_text, [(section, open_order), ...]) for changed sections."""
    moves = []
    for section, pos, i, region_end, rows in reversed(roadmap_sections(text)):
        parsed = [row_cells(r) for r in rows]
        parsed = [(nid, c) for nid, c in parsed if nid]
        open_rows = [(n, c) for n, c in parsed if c[2] in ("todo", "issue")]
        closed_rows = [(n, c) for n, c in parsed if c[2] in ("done", "reviewed")]
        open_rows.sort(key=lambda nc: (-int(nc[1][3] or 0), task_id_key(nc[0])))
        closed_rows.sort(key=lambda nc: task_id_key(nc[0]))
        for _, c in closed_rows:
            c[3] = "0"
        new_rows = [fmt_row(n, c) for n, c in open_rows + closed_rows]
        if new_rows != rows:
            lines = text[pos:].split("\n")
            lines[i:region_end] = new_rows
            text = text[:pos] + "\n".join(lines)
            moves.append((section, [n for n, _ in open_rows]))
    return text, moves


def cmd_re_rank(cwd, args):
    """Deterministic re-rank: no judgment, only the (defer desc, id asc)
    order within each section. Run at batch boundaries before picking the
    next task."""
    road = Path(cwd) / PLANNING_DIR / "ROADMAP.md"
    if not road.exists():
        sys.exit("error: .w1mer/ROADMAP.md missing (run 'w1mer init')")
    text = road.read_text(encoding="utf-8")
    new_text, moves = re_rank_roadmap(text)
    road.write_text(new_text, encoding="utf-8")
    if moves:
        for section, order in moves:
            print(f"{section}: " + ", ".join(order))
    else:
        print("no changes")


def preorder_sort(ids, domain_order=None):
    def key(i):
        s = str(i)
        if domain_order:
            m = re.match(r"^(?:PERF_)?(\w+?)(?:_\d+)?$", s)
            # PERF_string_01 → domain "string", seq 01
            dm = re.match(r"PERF_(\w+)_(\d+)$", s)
            if dm:
                dom, seq = dm.group(1), int(dm.group(2))
                dom_idx = domain_order.index(dom) if dom in domain_order else len(domain_order)
                return (dom_idx, seq)
        prefix = re.split(r"\d", s, maxsplit=1)[0]  # leading non-digit prefix
        nums = tuple(int(m) for m in re.findall(r"\d+", s))
        return (prefix, nums, s)

    return sorted(ids, key=key)


def task_shown_set(args):
    """Which task states `list` shows. Default: todo + issue (the active work).
    --all shows all four; any of --todo/--done/--issue/--reviewed shows exactly
    those (replacing the default)."""
    if args.all:
        return {"todo", "done", "reviewed", "issue"}
    selected = {s for s, on in (("todo", args.todo), ("done", args.done),
                                 ("issue", args.issue), ("reviewed", args.reviewed)) if on}
    return selected or {"todo", "issue"}


def list_codebase_modules(cwd):
    idx = Path(cwd) / PLANNING_DIR / "codebase" / "INDEX.md"
    if not idx.exists():
        return
    rows = []
    for line in idx.read_text(encoding="utf-8").splitlines():
        m = re.match(r"^\|(.+)\|\s*$", line)
        if not m:
            continue
        cells = [c.strip() for c in m.group(1).split("|")]
        if len(cells) < 3 or cells[0] == "module" or set(cells[0]) <= {"-"}:
            continue
        rows.append(cells)
    if rows:
        print("\n[codebase]")
    for cells in rows:
        module, doc = cells[0], cells[1]
        sync = cells[2] if len(cells) > 2 else ""
        print(f"  {module:<12} {doc:<24} {sync}")


def cmd_list(cwd, cfg, args):
    if args.type:
        types = {args.type: get_type(cfg, args.type)}
    else:
        types = cfg.get("types", {})
    shown = task_shown_set(args)
    root = Path(cwd) / PLANNING_DIR
    for tname, tdef in types.items():
        if tname == "task":
            list_roadmap_tasks(cwd, shown)
            continue
        files = collect_files(tdef, cfg)
        if not files:
            continue
        print(f"\n[{tname}]")
        for nid in preorder_sort(files, tdef.get("domains")):
            meta, _ = read_frontmatter(files[nid])
            print(f"  {nid:<8} {meta.get('state','?'):<14} {meta.get('title','')}")
    if not args.type:
        list_codebase_modules(cwd)


def list_roadmap_tasks(cwd, shown):
    """Print task rows in pick order: sections in file order (marker order =
    priority order; the template puts perf first, backlog last), within a
    section open rows by (defer desc, id asc), closed rows below by id. The
    top open row is marked `*` (next pick)."""
    road = Path(cwd) / PLANNING_DIR / "ROADMAP.md"
    if not road.exists():
        return
    text = road.read_text(encoding="utf-8")
    rows = []
    for section, pos, i, region_end, srows in roadmap_sections(text):
        for r in srows:
            nid, cells = row_cells(r)
            if nid and cells[2] in shown:
                rows.append((section, nid, cells[2], int(cells[3] or 0), cells[0]))
    if not rows:
        return
    print("\n[task]")
    ordered = []
    for section in dict.fromkeys(r[0] for r in rows):  # file order, unique
        sec = [r for r in rows if r[0] == section]
        open_r = sorted((r for r in sec if r[2] in ("todo", "issue")),
                       key=lambda r: (-r[3], task_id_key(r[1])))
        closed_r = sorted((r for r in sec if r[2] in ("done", "reviewed")),
                          key=lambda r: task_id_key(r[1]))
        ordered.extend(open_r + closed_r)
    next_marked = False
    for section, nid, status, defer, title in ordered:
        star = ""
        if not next_marked and status in ("todo", "issue"):
            star = "*"
            next_marked = True
        print(f"  {star:<2} {nid:<8} {status:<10} defer={defer:<2} {title}")


def cmd_doctor(cwd, cfg):
    """Check archive/install health without modifying anything.

    Errors are structural (corrupt schema/STATE, duplicate or unresolved ids);
    warnings are legacy drift (hand-written docs outside the series, stale
    agent copies). Exit code 1 only when errors exist.
    """
    root = Path(cwd) / PLANNING_DIR
    errors, warns = [], []

    for tname, tdef in cfg.get("types", {}).items():
        if tname == "task":
            if not (root / "ROADMAP.md").exists():
                errors.append("task: .w1mer/ROADMAP.md missing")
            continue
        d = root / tdef["dir"]
        if not d.is_dir():
            warns.append(f"{tname}: directory {tdef['dir']}/ missing (no entries yet)")
            continue
        seen = {}
        no_id = []
        for p in sorted(d.glob("*.md")):
            if p.name in ("INDEX.md", "CHANGES.md") or p.name.startswith("."):
                continue
            meta, _ = read_frontmatter(p)
            nid = meta.get("id")
            if not nid:
                no_id.append(p.name)
            elif "{" in nid:
                warns.append(f"{tname}: unresolved id template {nid!r} in {p.name} "
                             f"(adopt it: w1mer adopt {tname} {p.relative_to(cwd)})")
            elif nid in seen:
                warns.append(f"{tname}: duplicate id {nid} ({seen[nid]} vs {p.name}); "
                             f"only one can be indexed")
            else:
                seen[nid] = p.name
        if no_id:
            shown = ", ".join(no_id[:3]) + (f", ... (+{len(no_id) - 3})" if len(no_id) > 3 else "")
            warns.append(f"{tname}: {len(no_id)} file(s) without frontmatter id are not indexed: {shown}")
        for sd in sorted(p for p in d.iterdir() if p.is_dir()):
            n = len(list(sd.glob("*.md")))
            if n:
                warns.append(f"{tname}: {sd.name}/ holds {n} unindexed file(s); "
                             f"adopt individually with 'w1mer adopt {tname} <path>'")

    sp = state_path(cwd)
    if sp.exists():
        try:
            state = json.loads(sp.read_text(encoding="utf-8"))
        except (json.JSONDecodeError, OSError) as e:
            errors.append(f"STATE.json unreadable: {e}")
        else:
            cur = state.get("current")
            if cur:
                entry = state.get("tasks", {}).get(cur)
                if entry is None:
                    errors.append(f"STATE.json: current={cur} has no task record")
                else:
                    missing = missing_roles(entry)
                    if entry.get("end") is None and missing:
                        warns.append(f"current batch {cur} is missing roles: {', '.join(missing)}")
                    if entry.get("delivered_by") == "incomplete":
                        warns.append(f"task {cur} was closed incomplete: "
                                     f"{', '.join(entry.get('missing_roles', []))}")

    for host, spec in HOSTS.items():
        dest = spec["dest"]
        if not dest.is_dir():
            continue
        src = spec["agents"]
        for f in sorted(src.glob("*")):
            if f.suffix not in (".md", ".toml"):
                continue
            installed = dest / f.name
            if not installed.exists():
                warns.append(f"{host}: agent {f.name} not installed in {dest}")
            elif installed.read_bytes() != f.read_bytes():
                warns.append(f"{host}: agent {f.name} differs from skill source "
                             f"(re-run 'w1mer install --host {host}')")

    found = shutil.which("w1mer")
    if found is None:
        warns.append("w1mer CLI is not on PATH")
    else:
        want = (SKILL_ROOT / "scripts" / "w1mer.py").resolve()
        try:
            got = Path(found).resolve()
        except OSError:
            got = None
        if got != want:
            warns.append(f"w1mer on PATH resolves to {found}, not this skill ({want})")
    if (Path(cwd) / "Cargo.toml").exists() and shutil.which("cargo") is None:
        warns.append("Cargo.toml present but cargo is not on PATH (non-interactive shell?)")

    for w in warns:
        print(f"WARN  {w}")
    for e in errors:
        print(f"ERROR {e}")
    print(f"doctor: {len(errors)} error(s), {len(warns)} warning(s)")
    return 1 if errors else 0


def cmd_build(cwd, cfg):
    root = Path(cwd) / PLANNING_DIR
    for tname, tdef in cfg.get("types", {}).items():
        d = root / tdef["dir"]
        idx = d / "INDEX.md"
        if not idx.exists():
            continue
        files = collect_files(tdef, cfg)
        rows = []
        cols = tdef.get("index", ["id", "title", "state", "doc"])
        for nid in preorder_sort(files, tdef.get("domains")):
            meta, _ = read_frontmatter(files[nid])
            vals = []
            for c in cols:
                if c == "doc":
                    vals.append(f"[{files[nid].name}]({files[nid].name})")
                else:
                    vals.append(esc_cell(meta.get(c, "")))
            rows.append("| " + " | ".join(vals) + " |")
        text = idx.read_text(encoding="utf-8")
        if "<!-- w1mer:rows -->" not in text:
            continue
        start = text.index("<!-- w1mer:rows -->") + len("<!-- w1mer:rows -->")
        end = text.index("<!-- /w1mer:rows -->")
        text = text[:start] + "\n" + "\n".join(rows) + "\n" + text[end:]
        idx.write_text(text, encoding="utf-8")
        rel = idx.resolve().relative_to(Path(cwd).resolve())
        print(f"built {rel}  ({len(rows)} rows)")


def codebase_modules(cwd):
    """Module names from codebase/INDEX.md — the `sync` tag namespace."""
    idx = Path(cwd) / PLANNING_DIR / "codebase" / "INDEX.md"
    if not idx.exists():
        return []
    mods = []
    for line in idx.read_text(encoding="utf-8").splitlines():
        m = re.match(r"^\|(.+)\|\s*$", line)
        if not m:
            continue
        cells = [c.strip() for c in m.group(1).split("|")]
        if len(cells) < 2 or cells[0] == "module" or set(cells[0]) <= {"-"}:
            continue
        mods.append(cells[0])
    return mods


def cmd_sync(cwd, cfg, args):
    """Compact: merge architecture-impact deltas from detail/CHANGES.md into
    the per-module codebase docs. Each delta line is tagged:
      - [gc] contract X changed
    (module names from codebase/INDEX.md). Untagged lines are listed as
    'unassigned'. --apply writes the deltas under a dated heading in each
    target doc and clears CHANGES.md."""
    root = Path(cwd) / PLANNING_DIR
    changes = root / "detail" / "CHANGES.md"
    if not changes.exists():
        sys.exit("error: .w1mer/detail/CHANGES.md missing (run 'w1mer init')")
    meta, body = read_frontmatter(changes)
    deltas = []
    in_deltas = False
    for line in body.splitlines():
        if line.strip() == "## Deltas":
            in_deltas = True
            continue
        if in_deltas and line.strip().startswith("- "):
            item = line.strip()[2:].strip()
            if item and item != "(empty)":
                deltas.append(item)
    if not deltas:
        print("no deltas in detail/CHANGES.md")
        return
    modules = codebase_modules(cwd)
    tagged = {d: [] for d in modules}
    unassigned = []
    for d in deltas:
        m = re.match(r"^\[([A-Za-z0-9_.-]+)\]\s*(.*)$", d)
        if m and m.group(1) in tagged:
            tagged[m.group(1)].append(m.group(2))
        else:
            unassigned.append(d)
    if not args.apply:
        for doc in modules:
            if tagged[doc]:
                print(f"-> {doc}.md")
                for t in tagged[doc]:
                    print(f"    {t}")
        if unassigned:
            print("-> unassigned")
            for t in unassigned:
                print(f"    {t}")
        print("(dry run; use --apply to write)")
        return
    # apply: append dated heading + deltas to each module doc, then clear CHANGES
    today = datetime.date.today().isoformat()
    for module in modules:
        if not tagged[module]:
            continue
        path = root / "codebase" / f"{module}.md"
        if not path.exists():
            sys.exit(f"error: {path} missing")
        block = "\n".join(f"- {t}" for t in tagged[module])
        text = path.read_text(encoding="utf-8").rstrip() + f"\n\n## Compact {today}\n\n{block}\n"
        path.write_text(text, encoding="utf-8")
        print(f"updated {module}.md  (+{len(tagged[module])} deltas)")
    new_body = body
    new_body = re.sub(r"(?ms)^## Deltas\n\n- .*$", "## Deltas\n\n- (empty)", new_body)
    write_frontmatter(changes, meta, new_body)
    print("cleared detail/CHANGES.md")


# ---------------------------------------------------------------------------

def main():
    p = argparse.ArgumentParser(prog="w1mer", description="metadata-driven archive CLI")
    sub = p.add_subparsers(dest="cmd", required=True)

    p_init = sub.add_parser("init", help="scaffold .w1mer/ from templates")

    p_bs = sub.add_parser("batch-start", help="record the batch boundary commit (gates completeness)")
    p_bs.add_argument("task", help="task id being started")
    p_bs.add_argument("--type", default="main", choices=["main", "sub"],
                     help="batch type (main|sub); picks the expected roles")

    p_be = sub.add_parser("batch-end", help="explicitly close the current task (end = HEAD)")
    p_be.add_argument("task")

    p_ens = sub.add_parser("ensure", help="idempotently make this task current (subagent startup)")
    p_ens.add_argument("task")
    p_ens.add_argument("--type", default="main", choices=["main", "sub"],
                      help="batch type (main|sub); picks the expected roles")

    p_show = sub.add_parser("show", help="show a task's committed diff (base..end) or a file at an endpoint")
    p_show.add_argument("task")
    p_show.add_argument("--stat", action="store_true", help="summary only")
    p_show.add_argument("--file", default=None, help="show a file's content at an endpoint instead of the diff")
    p_show.add_argument("--at", default="end", choices=["base", "end"],
                        help="which endpoint for --file (default end)")

    sub.add_parser("status", help="show current batch state + completeness")

    p_rj = sub.add_parser("role-join", help="mark a role as launched (subagent startup)")
    p_rj.add_argument("task")
    p_rj.add_argument("role")

    p_install = sub.add_parser("install", help="install host agents + CLI launcher")
    p_install.add_argument("--host", default="opencode", help="opencode | claude-code | codex | all (default: opencode)")
    p_install.add_argument("--no-cli", action="store_true", help="skip installing the w1mer CLI launcher")
    p_install.add_argument("--link", action="store_true", help="symlink the CLI to the skill instead of a launcher script")
    p_install.add_argument("--bin-dir", default=None, help="directory to install the CLI launcher (default: first writable PATH dir)")
    p_install.add_argument("--list", dest="list_only", action="store_true", help="show where things would install, do nothing")

    p_new = sub.add_parser("new", help="create an entry")
    p_new.add_argument("type")
    p_new.add_argument("--parent", default=None, help="derive child id from parent for {roadmap} types (e.g. 05 -> 05.1); ignored by sequence types")
    p_new.add_argument("--title", default=None)
    p_new.add_argument("--doc", default=None, help="doc column (task rows)")
    p_new.add_argument("--slug", default=None, help="file slug (overrides auto from title)")
    p_new.add_argument("--domain", default=None, help="perf domain")
    p_new.add_argument("--state", default=None, help="initial state (default: type's first state)")
    p_new.add_argument("--section", default=None, help="task section (marker in ROADMAP.md; template: perf/bug/feature/infra/backlog)")

    p_adopt = sub.add_parser("adopt", help="adopt a hand-written doc into a type's canonical series")
    p_adopt.add_argument("type")
    p_adopt.add_argument("path", help="existing .md file (inside .w1mer/)")
    p_adopt.add_argument("--title", default=None, help="override the title (default: frontmatter / H1 / filename)")
    p_adopt.add_argument("--slug", default=None, help="override the file slug")
    p_adopt.add_argument("--task", default=None, help="link the document to a task id (frontmatter `task`)")
    p_adopt.add_argument("--domain", default=None, help="perf domain")
    p_adopt.add_argument("--state", default=None, help="initial state (default: existing / type's first state)")
    p_adopt.add_argument("--dry-run", action="store_true", help="print the target id/name, change nothing")
    p_adopt.add_argument("--no-build", action="store_true", help="do not rebuild INDEX files")

    sub.add_parser("doctor", help="check archive/install health (read-only)")

    p_set = sub.add_parser("set", help="update an entry's state (task also accepts --effect)")
    p_set.add_argument("type")
    p_set.add_argument("id")
    p_set.add_argument("--state", default=None)
    p_set.add_argument("--effect", default=None, help="effect summary (task rows only)")
    p_set.add_argument("--register-if-missing", dest="register_if_missing",
                       action="store_true", default=None,
                       help="task: register the row in ROADMAP.md first if it is missing")
    p_set.add_argument("--title", default=None, help="title (register-if-missing only)")
    p_set.add_argument("--doc", default=None, help="doc column (register-if-missing only)")
    p_set.add_argument("--section", default=None, help="task section (marker in ROADMAP.md; template: perf/bug/feature/infra/backlog) — move the row; register-if-missing only")

    p_defer = sub.add_parser("defer", help="increment a task row's defer counter (orchestrator skipped it)")
    p_defer.add_argument("id", help="task id")

    p_rr = sub.add_parser("re-rank", help="re-sort ROADMAP sections by (defer desc, id asc); closed rows sink")

    p_list = sub.add_parser("list", help="list entries")
    p_list.add_argument("--type", default=None)
    p_list.add_argument("--all", action="store_true", help="task: show all four states")
    p_list.add_argument("--todo", action="store_true", help="task: include todo")
    p_list.add_argument("--done", action="store_true", help="task: include done")
    p_list.add_argument("--issue", action="store_true", help="task: include issue")
    p_list.add_argument("--reviewed", action="store_true", help="task: include reviewed")

    sub.add_parser("build", help="regenerate INDEX files")

    p_sync = sub.add_parser("sync", help="compact architecture deltas into per-module codebase docs")
    p_sync.add_argument("--apply", action="store_true", help="write deltas + clear CHANGES (default: dry run)")

    args = p.parse_args()
    if args.cmd == "init":
        cmd_init(Path.cwd())
        return
    if args.cmd == "install":
        cmd_install(args)
        return
    if args.cmd == "batch-start":
        cmd_batch_start(Path.cwd(), args)
        return
    if args.cmd == "batch-end":
        cmd_batch_end(Path.cwd(), args)
        return
    if args.cmd == "ensure":
        cmd_ensure(Path.cwd(), args)
        return
    if args.cmd == "status":
        cmd_status(Path.cwd(), args)
        return
    if args.cmd == "role-join":
        cmd_role_join(Path.cwd(), args)
        return
    cfg = load_config(Path.cwd())
    apply_defaults(args, cfg)
    if args.cmd == "new":
        cmd_new(Path.cwd(), cfg, args)
    elif args.cmd == "adopt":
        cmd_adopt(Path.cwd(), cfg, args)
    elif args.cmd == "doctor":
        sys.exit(cmd_doctor(Path.cwd(), cfg))
    elif args.cmd == "set":
        cmd_set(Path.cwd(), cfg, args)
    elif args.cmd == "list":
        cmd_list(Path.cwd(), cfg, args)
    elif args.cmd == "build":
        cmd_build(Path.cwd(), cfg)
    elif args.cmd == "show":
        cmd_show(Path.cwd(), cfg, args)
    elif args.cmd == "sync":
        cmd_sync(Path.cwd(), cfg, args)
    elif args.cmd == "defer":
        cmd_defer(Path.cwd(), args)
    elif args.cmd == "re-rank":
        cmd_re_rank(Path.cwd(), args)


if __name__ == "__main__":
    try:
        main()
    except BrokenPipeError:
        # stdout was closed early (e.g. `w1mer list | head`); exit quietly
        # instead of printing a traceback.
        with contextlib.suppress(OSError):
            sys.stdout.close()
        sys.exit(0)
