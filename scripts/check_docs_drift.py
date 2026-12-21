#!/usr/bin/env python3
"""Check that the skill docs, READMEs and templates track the Rust CLI.

Three independent drift checks:

1. Every `w1mer <subcommand>` mentioned in the skill docs (SKILL.md,
   references/*.md, roles/*.md) must be a real top-level subcommand. The
   subcommand set is parsed offline from the `enum Cmd` block in
   cli/src/main.rs, so this runs in CI without building the binary.
2. Every concrete version mention in the version-bearing docs must match
   `cli/Cargo.toml` (release download URLs, `require --min`, `min_cli`, and
   target-version prose). Lines that explicitly describe history (for
   example "Since 0.5.0") are exempt; a line can also opt out with the
   `docs-drift: historical-version` marker.
3. Retired series-directory paths (`.w1mer/detail/...`, `review/`, ...)
   must not appear in current-flow docs. The only exception is
   w1mer/references/archive.md, and only inside a section explicitly marked
   with `<!-- docs-drift: allow-legacy-series-paths -->` for a legacy
   migration example.

Exit status is 0 when everything agrees and 1 when any drift is found.
"""

from __future__ import annotations

import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
CARGO_TOML = ROOT / "cli" / "Cargo.toml"
MAIN_RS = ROOT / "cli" / "src" / "main.rs"

SKILL = ROOT / "w1mer" / "SKILL.md"
README = ROOT / "README.md"
README_ZH = ROOT / "docs" / "README-zh.md"
CLI_README = ROOT / "cli" / "README.md"
SCHEMA = ROOT / "w1mer" / "templates" / "schema.yaml"
ARCHIVE_REF = ROOT / "w1mer" / "references" / "archive.md"
INSTALL_SH = ROOT / "install.sh"

SKILL_DOCS = [
    SKILL,
    *sorted((ROOT / "w1mer" / "references").glob("*.md")),
    *sorted((ROOT / "w1mer" / "roles").glob("*.md")),
]

VERSION_DOCS = [SKILL, README, README_ZH, CLI_README, SCHEMA, INSTALL_SH]

RETIRED_PATH_DOCS = [
    SKILL,
    README,
    *sorted((ROOT / "docs").glob("*.md")),
    CLI_README,
    *sorted((ROOT / "w1mer" / "references").glob("*.md")),
    *sorted((ROOT / "w1mer" / "roles").glob("*.md")),
]

# Lowercase words that may follow `w1mer` in prose without naming a command.
# Placeholders (`w1mer <command>`) and flags (`w1mer --help`) never match the
# command-shaped regex below, so only natural-language nouns belong here.
ALLOWED_NON_COMMANDS = {
    "binary",
    "cli",
    "project",
    "repo",
    "repository",
    "skill",
}

LEGACY_ARCHIVE_MARKER = "docs-drift: allow-legacy-series-paths"
HISTORICAL_VERSION_MARKER = "docs-drift: historical-version"
HISTORICAL_LINE_RE = re.compile(
    r"(?i)\b(?:since|pre-|before|legacy|historical|formerly|old|retired)\b"
    r"|历史|此前|旧版|已退役"
)

COMMAND_RE = re.compile(r"(?<![\w./-])w1mer[ \t]+([a-z][a-z0-9-]*)")
SEMVER_RE = re.compile(
    r"(?<![0-9.])(?:0|[1-9]\d*)\.(?:0|[1-9]\d*)\.(?:0|[1-9]\d*)(?![0-9.])"
)
RETIRED_PATH_RE = re.compile(
    r"\.w1mer/(?:detail|review|bug_reason|performance|results)\b"
    r"|(?<![\w./-])(?:detail|review|bug_reason|performance|results)/[\w.<>/-]*"
)


def read_text(path: Path) -> str:
    return path.read_text(encoding="utf-8")


def cargo_version() -> str:
    text = read_text(CARGO_TOML)
    section = re.search(
        r"^\[package\]\s*(.*?)(?=^\[|\Z)", text, re.MULTILINE | re.DOTALL
    )
    if not section:
        raise SystemExit(f"cannot find [package] in {CARGO_TOML}")
    match = re.search(r'^version\s*=\s*"([^"]+)"', section.group(1), re.MULTILINE)
    if not match:
        raise SystemExit(f"cannot find [package] version in {CARGO_TOML}")
    return match.group(1)


def kebab_case(variant: str) -> str:
    return re.sub(r"(?<!^)(?=[A-Z])", "-", variant).lower()


def parse_enum_variants(source: str, enum_name: str) -> list[str]:
    """Read top-level variant names from a clap `#[derive(Subcommand)]` enum.

    Handles both `#[command(name = "literal")]` overrides and the default
    kebab-case rendering of CamelCase variants. Only declarations at the
    enum's own brace depth are collected, so struct variant fields are
    ignored.
    """
    match = re.search(rf"enum\s+{enum_name}\s*\{{", source)
    if not match:
        raise SystemExit(f"cannot find enum {enum_name} in {MAIN_RS}")
    start = match.end()
    depth = 1
    index = start
    while index < len(source) and depth:
        if source[index] == "{":
            depth += 1
        elif source[index] == "}":
            depth -= 1
        index += 1
    body = source[start : index - 1]

    variants: list[str] = []
    pending_name: str | None = None
    local_depth = 0
    for line in body.splitlines():
        stripped = line.strip()
        if local_depth == 0:
            attr = re.search(r'#\[command\(name\s*=\s*"([^"]+)"\)\]', stripped)
            if attr:
                pending_name = attr.group(1)
            variant = re.match(r"([A-Z][A-Za-z0-9]*)\s*[,{(]", stripped)
            if variant:
                name = pending_name or kebab_case(variant.group(1))
                variants.append(name)
                pending_name = None
        local_depth += line.count("{") - line.count("}")
    return variants


def check_commands(findings: list[str]) -> int:
    variants = set(parse_enum_variants(read_text(MAIN_RS), "Cmd"))
    mentions = 0
    for doc in SKILL_DOCS:
        for lineno, line in enumerate(read_text(doc).splitlines(), 1):
            for match in COMMAND_RE.finditer(line):
                token = match.group(1)
                mentions += 1
                if token in ALLOWED_NON_COMMANDS:
                    continue
                if token not in variants:
                    rel = doc.relative_to(ROOT)
                    findings.append(
                        f"{rel}:{lineno}: `w1mer {token}` is not a top-level subcommand"
                    )
    return mentions


def check_versions(findings: list[str], expected: str) -> int:
    mentions = 0
    for doc in VERSION_DOCS:
        for lineno, line in enumerate(read_text(doc).splitlines(), 1):
            if HISTORICAL_VERSION_MARKER in line or HISTORICAL_LINE_RE.search(line):
                continue
            for match in SEMVER_RE.finditer(line):
                mention = match.group(0)
                mentions += 1
                if mention != expected:
                    rel = doc.relative_to(ROOT)
                    findings.append(
                        f"{rel}:{lineno}: version {mention} disagrees with "
                        f"cli/Cargo.toml {expected}"
                    )
    return mentions


def check_retired_paths(findings: list[str]) -> int:
    mentions = 0
    for doc in RETIRED_PATH_DOCS:
        allow_legacy = False
        is_archive = doc == ARCHIVE_REF
        for lineno, line in enumerate(read_text(doc).splitlines(), 1):
            if is_archive and re.match(r"^#{1,6}\s", line):
                allow_legacy = False
            if is_archive and LEGACY_ARCHIVE_MARKER in line:
                allow_legacy = True
                continue
            if RETIRED_PATH_RE.search(line):
                mentions += 1
                if allow_legacy:
                    continue
                rel = doc.relative_to(ROOT)
                findings.append(
                    f"{rel}:{lineno}: retired series path in current-flow docs: "
                    f"{line.strip()}"
                )
    return mentions


def main() -> int:
    expected = cargo_version()
    findings: list[str] = []
    command_mentions = check_commands(findings)
    version_mentions = check_versions(findings, expected)
    retired_mentions = check_retired_paths(findings)

    if findings:
        print("documentation drift found:")
        for finding in findings:
            print(f"  {finding}")
        return 1
    print(
        "ok: "
        f"{len(SKILL_DOCS)} command doc(s), {command_mentions} command mention(s); "
        f"{len(VERSION_DOCS)} version doc(s), {version_mentions} version mention(s); "
        f"{len(RETIRED_PATH_DOCS)} layout doc(s), {retired_mentions} legacy mention(s) "
        f"allowlisted; target version {expected}"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
