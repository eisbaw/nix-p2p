#!/usr/bin/env python3
"""Ensure no Rust proptest hardcodes a case count that ignores PROPTEST_CASES.

Property tests in this workspace must honour the `PROPTEST_CASES` environment
variable so fast gates (`just cargo-test`) and exploration runs (`just prop`,
`just fuzz-smoke`) can scale case counts without editing source.

Patterns flagged in Rust sources that reference `proptest`:
  1. `ProptestConfig::with_cases(...)` or `Config::with_cases(...)`.
  2. `ProptestConfig { ... cases: <int literal> ... }` or
     `Config { ... cases: <int literal> ... }`.
  3. `ProptestConfig { ... cases ... }` or `Config { ... cases ... }` in a file
     that does not read `"PROPTEST_CASES"`.
  4. `.cases = <int literal>` (or `.cases = <expr>` when the file does not read
     `"PROPTEST_CASES"`).

Permitted:
  * `ProptestConfig::default()` / `Config::default()` (proptest reads
    `PROPTEST_CASES` itself).
  * `Config { cases, ..Config::default() }` in a runner helper that parses
    `std::env::var("PROPTEST_CASES")`.
  * Comments mentioning the forbidden patterns.
  * Non-proptest files with an unrelated `Config` struct.

Exit codes:
  0  clean (or `--self-test` passed)
  1  one or more violations found
  2  the check could not be performed (self-test failed or zero files scanned)
"""

from __future__ import annotations

import argparse
import re
import sys
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent

EXIT_OK = 0
EXIT_VIOLATION = 1
EXIT_CANNOT_CHECK = 2

SKIP_DIRS = {".git", "target", "result", "fixtures", "backlog", ".direnv", "vendor"}

_PROPTEST_REF = re.compile(r"\b(?:proptest|ProptestConfig)\b")
_WITH_CASES = re.compile(r"\b(?:ProptestConfig|Config)\s*::\s*with_cases\s*\(")
_CONFIG_LITERAL = re.compile(r"\b(?:ProptestConfig|Config)\s*\{")
_CASES_INT_LITERAL = re.compile(
    r"(?<![A-Za-z0-9_])cases\s*:\s*[0-9][0-9_]*(?:u32|usize|u64)?\b"
)
_CASES_FIELD = re.compile(r"(?<![A-Za-z0-9_])cases\s*(?::|,|\})")
_DOT_CASES_INT = re.compile(r"\.\s*cases\s*=\s*[0-9][0-9_]*(?:u32|usize|u64)?\b")
_DOT_CASES_ASSIGN = re.compile(r"\.\s*cases\s*=")


def strip_rust_comments(source: str) -> str:
    """Replace Rust line and nested block comments with spaces, keeping newlines."""
    out: list[str] = []
    i = 0
    n = len(source)
    block_depth = 0
    in_string = False
    while i < n:
        ch = source[i]
        nxt = source[i + 1] if i + 1 < n else ""
        if block_depth > 0:
            if ch == "/" and nxt == "*":
                block_depth += 1
                out.append("  ")
                i += 2
            elif ch == "*" and nxt == "/":
                block_depth -= 1
                out.append("  ")
                i += 2
            elif ch == "\n":
                out.append("\n")
                i += 1
            else:
                out.append(" ")
                i += 1
            continue
        if in_string:
            out.append(ch)
            if ch == "\\" and i + 1 < n:
                out.append(nxt)
                i += 2
            elif ch == '"':
                in_string = False
                i += 1
            else:
                i += 1
            continue
        if ch == "'" and i + 2 < n and source[i + 1] == '"' and source[i + 2] == "'":
            out.append(source[i : i + 3])
            i += 3
        elif ch == "'" and i + 3 < n and source[i + 1] == "\\" and source[i + 3] == "'":
            out.append(source[i : i + 4])
            i += 4
        elif ch == '"':
            in_string = True
            out.append(ch)
            i += 1
        elif ch == "/" and nxt == "/":
            while i < n and source[i] != "\n":
                out.append(" ")
                i += 1
        elif ch == "/" and nxt == "*":
            block_depth = 1
            out.append("  ")
            i += 2
        else:
            out.append(ch)
            i += 1
    return "".join(out)


def _line_of(text: str, pos: int) -> int:
    return text.count("\n", 0, pos) + 1


def _balanced_brace_body(text: str, open_brace: int) -> tuple[str, int]:
    """Return (body_inside_braces, end_index) starting at the `{` at `open_brace`."""
    depth = 0
    i = open_brace
    n = len(text)
    in_string = False
    while i < n:
        ch = text[i]
        if in_string:
            if ch == "\\" and i + 1 < n:
                i += 2
                continue
            if ch == '"':
                in_string = False
            i += 1
            continue
        if ch == "'" and i + 2 < n and text[i + 1] == '"' and text[i + 2] == "'":
            i += 3
            continue
        if ch == "'" and i + 3 < n and text[i + 1] == "\\" and text[i + 3] == "'":
            i += 4
            continue
        if ch == '"':
            in_string = True
        elif ch == "{":
            depth += 1
        elif ch == "}":
            depth -= 1
            if depth == 0:
                return text[open_brace + 1 : i], i
        i += 1
    return text[open_brace + 1 :], n


def scan_source(label: str, source: str) -> list[str]:
    """Scan one Rust source string for hardcoded proptest case counts."""
    cleaned = strip_rust_comments(source)
    if not _PROPTEST_REF.search(cleaned):
        return []

    reads_env = '"PROPTEST_CASES"' in cleaned
    violations: list[str] = []

    for match in _WITH_CASES.finditer(cleaned):
        line = _line_of(cleaned, match.start())
        violations.append(
            f"{label}:{line}: hardcoded `with_cases(...)` ignores PROPTEST_CASES"
        )

    for match in _CONFIG_LITERAL.finditer(cleaned):
        open_brace = match.end() - 1
        body, _ = _balanced_brace_body(cleaned, open_brace)
        lit = _CASES_INT_LITERAL.search(body)
        if lit is not None:
            line = _line_of(cleaned, open_brace + 1 + lit.start())
            violations.append(
                f"{label}:{line}: hardcoded integer `cases:` in proptest config "
                "ignores PROPTEST_CASES"
            )
            continue
        if not reads_env:
            field = _CASES_FIELD.search(body)
            if field is not None:
                line = _line_of(cleaned, open_brace + 1 + field.start())
                violations.append(
                    f"{label}:{line}: proptest config overrides `cases` without "
                    "reading PROPTEST_CASES"
                )

    for match in _DOT_CASES_ASSIGN.finditer(cleaned):
        line = _line_of(cleaned, match.start())
        if _DOT_CASES_INT.match(cleaned, match.start()):
            violations.append(
                f"{label}:{line}: hardcoded `.cases = <int>` ignores PROPTEST_CASES"
            )
        elif not reads_env:
            violations.append(
                f"{label}:{line}: `.cases = ...` overrides case count without "
                "reading PROPTEST_CASES"
            )

    return violations


def workspace_crate_dirs(repo: Path) -> list[Path]:
    """First-party workspace crate directories from Cargo.toml (excluding vendor/)."""
    manifest = tomllib.loads((repo / "Cargo.toml").read_text())
    dirs: list[Path] = []
    for member in manifest.get("workspace", {}).get("members", []):
        path = repo / member
        if SKIP_DIRS & set(Path(member).parts):
            continue
        if path.is_dir():
            dirs.append(path)
    fuzz_dir = repo / "fuzz"
    if fuzz_dir.is_dir():
        dirs.append(fuzz_dir)
    return dirs


def scan_repo(repo: Path) -> tuple[list[str], int]:
    violations: list[str] = []
    scanned = 0
    for crate_dir in workspace_crate_dirs(repo):
        for source in sorted(crate_dir.rglob("*.rs")):
            if SKIP_DIRS & set(source.relative_to(repo).parts):
                continue
            scanned += 1
            rel = str(source.relative_to(repo))
            violations.extend(scan_source(rel, source.read_text()))
    return violations, scanned


SELF_TEST_CASES: list[tuple[str, str, bool]] = [
    (
        "ProptestConfig::with_cases literal",
        "use proptest::prelude::*;\n"
        "fn cfg() -> ProptestConfig { ProptestConfig::with_cases(64) }\n",
        True,
    ),
    (
        "qualified Config::with_cases",
        "fn cfg() { let _ = proptest::test_runner::Config::with_cases(100); }\n",
        True,
    ),
    (
        "ProptestConfig struct literal with hardcoded integer cases",
        "use proptest::prelude::*;\n"
        "fn cfg() -> ProptestConfig {\n"
        "    ProptestConfig { cases: 32, ..ProptestConfig::default() }\n"
        "}\n",
        True,
    ),
    (
        "Config struct literal with integer cases even when PROPTEST_CASES mentioned",
        "use proptest::test_runner::Config;\n"
        'const _K: &str = "PROPTEST_CASES";\n'
        "fn cfg() -> Config { Config { cases: 1_000u32, ..Config::default() } }\n",
        True,
    ),
    (
        "ProptestConfig struct literal overriding cases via variable without env",
        "use proptest::prelude::*;\n"
        "fn cfg(n: u32) -> ProptestConfig {\n"
        "    ProptestConfig { cases: n, ..ProptestConfig::default() }\n"
        "}\n",
        True,
    ),
    (
        "Config struct literal shorthand cases without PROPTEST_CASES",
        "use proptest::test_runner::Config;\n"
        "fn cfg(cases: u32) -> Config { Config { cases, ..Config::default() } }\n",
        True,
    ),
    (
        "mutating .cases = literal",
        "use proptest::prelude::*;\n"
        "fn cfg() -> ProptestConfig {\n"
        "    let mut c = ProptestConfig::default();\n"
        "    c.cases = 16;\n"
        "    c\n"
        "}\n",
        True,
    ),
    (
        "ProptestConfig::default() honours PROPTEST_CASES",
        "use proptest::prelude::*;\n"
        "fn cfg() -> ProptestConfig { ProptestConfig::default() }\n",
        False,
    ),
    (
        "runner reading PROPTEST_CASES env var into Config { cases, .. }",
        "use proptest::test_runner::Config;\n"
        "fn cfg() -> Config {\n"
        '    let cases = std::env::var("PROPTEST_CASES").ok()\n'
        "        .and_then(|v| v.parse().ok()).unwrap_or(64);\n"
        "    Config { cases, ..Config::default() }\n"
        "}\n",
        False,
    ),
    (
        "forbidden patterns inside line and nested block comments",
        "use proptest::prelude::*;\n"
        "// Never write ProptestConfig::with_cases(64)\n"
        "/* outer /* ProptestConfig { cases: 10, ..ProptestConfig::default() } */ */\n"
        "fn cfg() -> ProptestConfig { ProptestConfig::default() }\n",
        False,
    ),
    (
        "char literal quote before hardcoded with_cases is still caught",
        "use proptest::prelude::*;\n"
        "const Q: char = '\"';\n"
        "fn cfg() -> ProptestConfig { ProptestConfig::with_cases(8) }\n",
        True,
    ),
    (
        "unrelated Config struct in a file without proptest",
        "struct Config { cases: u32 }\nfn make() -> Config { Config { cases: 10 } }\n",
        False,
    ),
]


def self_test() -> list[str]:
    failures: list[str] = []
    for label, source, must_flag in SELF_TEST_CASES:
        found = scan_source("synthetic.rs", source)
        if must_flag and not found:
            failures.append(f"'{label}' should have been FLAGGED but passed clean")
        elif not must_flag and found:
            failures.append(f"'{label}' should be clean but was flagged: {found}")
    return failures


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--self-test",
        action="store_true",
        help="run only the synthetic self-test to prove the guard bites",
    )
    args = parser.parse_args()

    failures = self_test()
    if failures:
        for failure in failures:
            print(f"check-proptest-cases self-test FAILED: {failure}", file=sys.stderr)
        return EXIT_CANNOT_CHECK

    flagged = sum(1 for _, _, must in SELF_TEST_CASES if must)
    clean = len(SELF_TEST_CASES) - flagged
    if args.self_test:
        print(
            f"check-proptest-cases: self-test passed ({flagged} bite cases caught, "
            f"{clean} clean cases passed)"
        )
        return EXIT_OK

    violations, scanned = scan_repo(ROOT)
    if scanned == 0:
        print(
            "check-proptest-cases: scanned ZERO .rs files; refusing vacuous pass",
            file=sys.stderr,
        )
        return EXIT_CANNOT_CHECK

    if violations:
        for violation in violations:
            print(f"proptest-cases violation: {violation}", file=sys.stderr)
        return EXIT_VIOLATION

    print(
        f"check-proptest-cases: self-test green ({flagged} bite cases caught); "
        f"scanned {scanned} .rs files across workspace crates — all proptests honour PROPTEST_CASES"
    )
    return EXIT_OK


if __name__ == "__main__":
    sys.exit(main())
