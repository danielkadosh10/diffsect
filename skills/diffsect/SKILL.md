---
name: diffsect
description: Isolate the exact breaking hunk(s) in a failing git diff using parallel 3-state delta debugging (`diffsect`) instead of guessing across large multi-file edits.
---

# diffsect — Surgical Hunk Bisection

Use `diffsect` whenever a multi-hunk edit or refactor breaks tests and the failing edit is not immediately obvious. Instead of burning turns reading every changed file and guessing, let `diffsect` run parallel delta debugging across isolated `git worktree` sandboxes and hand you the exact 1-minimal culprit hunk(s).

## When to invoke

- Your working tree has **3+ hunks** (or multiple modified files) and a test command that passed at `HEAD` now fails.
- You want to verify whether a regression comes from a single hunk or a coupled pair of hunks before editing further.
- You want to surgically strip a breaking hunk while keeping the rest of a refactor intact.

## Usage

### Via MCP (preferred when `diffsect mcp` is configured)
1. Call `bisect_diff` with `test_cmd` (e.g. `pytest tests/test_auth.py` or `cargo test parse_header`).
2. Pass `fail_match` (regex) if you want to lock onto a specific assertion error and treat unrelated crashes as `UNRESOLVED`.
3. Inspect the returned `culprits` array and `clean_rest_verdict`, then fix only the culprit hunk(s).

### Via CLI
```bash
# Isolate the breaking hunk(s) without touching the working tree
diffsect --json "pytest tests/test_auth.py"

# Lock onto a specific error signature
diffsect --fail-match "AssertionError: expected 850" "pytest tests/"

# Bisect a PR branch against main
diffsect --range main..HEAD "cargo test"

# Surgically revert ONLY the culprit hunk while keeping all other edits
diffsect --revert-culprit "pytest tests/"
```

## Interpreting results

- **`clean_rest_verdict: pass`** — Removing only the culprit hunk(s) restores a passing test suite; all other hunks are confirmed clean.
- **`clean_rest_verdict: fail`** — Multiple independent bugs exist in the diff; re-run with `--all` (or `find_all: true`) to isolate every independent culprit.
- **`clean_rest_verdict: unresolved`** — Remaining hunks depend on symbols/imports inside the culprit hunk; edit the culprit in place rather than reverting it blindly.
