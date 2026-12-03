# diffsect

`git bisect` for hunks. Isolate the exact breaking hunk(s) in an uncommitted diff, PR branch, or patch file using parallel delta debugging in temporary git worktrees.

[![CI](https://github.com/danielkadosh10/diffsect/actions/workflows/ci.yml/badge.svg)](https://github.com/danielkadosh10/diffsect/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/danielkadosh10/diffsect)](https://github.com/danielkadosh10/diffsect/releases)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

![diffsect demo](assets/demo.gif)

`git bisect` only works on commits. When a coding agent (Claude Code, Codex, OpenCode) or a big refactor leaves 20 uncommitted hunks across 5 files and breaks a test, you usually end up reading half the diff or watching the agent guess in circles.

`diffsect` bisects the diff itself. It splits your changes into hunks, tests subsets in parallel inside temporary `git worktree` checkouts (never touching your working tree), finds the smallest set of hunks that still triggers the failure, and checks whether removing just those hunks makes the tests pass again.

## Quick start

Linux / macOS (prebuilt binary):

```bash
curl -fsSL https://raw.githubusercontent.com/danielkadosh10/diffsect/main/install.sh | sh
```

Or build from source with Cargo (Windows zip binaries are also on [GitHub Releases](https://github.com/danielkadosh10/diffsect/releases)):

```bash
cargo install --git https://github.com/danielkadosh10/diffsect
```

Run the built-in demo (creates a temp 20-hunk / 5-file repo and bisects it in under a second):

```bash
diffsect demo
```

## Common commands

```bash
# Find what broke tests in your uncommitted changes
diffsect "pytest tests/test_auth.py"

# Split nearby edits in the same file into line-level hunks (-U0)
diffsect --fine "pytest tests/test_auth.py"

# Revert only the breaking hunk(s) and keep the rest of your edits
diffsect --revert-culprit "pytest tests/test_auth.py"
diffsect --revert-culprit --dry-run "pytest tests/test_auth.py"

# Match a specific error message (other non-zero exits count as UNRESOLVED)
diffsect --fail-match "AssertionError: expected 200" "pytest tests/"

# Bisect a commit range, staged changes, or an external patch file
diffsect --range main..HEAD "cargo test"
diffsect --staged "npm test"
diffsect --patch changes.diff "pytest"

# Find every independent breaking hunk if there is more than one bug
diffsect --all "pytest tests/"

# Machine-readable JSON output
diffsect --json "pytest tests/"
```

### Gitignored dependencies and parallel worker slots

Fresh git worktrees do not contain gitignored folders. By default, `diffsect` symlinks top-level gitignored runtime directories (`node_modules`, `.venv`, `venv`, `.tox`) from your repo root into each temporary worktree and keeps them intact between probes. Pass `--symlink <path>` for custom directories or `--no-auto-symlink` to turn this off.

Each probe also receives `DIFFSECT_SLOT` (`0`, `1`, ...) in its environment so stateful test suites can isolate per-worker ports, scratch databases, or `CARGO_TARGET_DIR` caches.

## Compared to `git bisect`

| | `git bisect` | `diffsect` |
|---|---|---|
| Granularity | Commits | Individual hunks (or line groups with `--fine`) |
| Works on uncommitted diffs | No | Yes (working tree, `--staged`, `--range`, `--patch`) |
| Modifies working tree | Yes | No (runs in temporary `git worktree` sandboxes) |
| Parallel execution | No | Yes (`-j 4` by default) |
| Split-hunk compile errors | Manual `git bisect skip` | Automatic `PASS` / `FAIL` / `UNRESOLVED` handling |
| Coupled multi-hunk bugs | N/A | Finds minimal coupled hunk sets via `ddmin` |
| Coding agent integration | CLI only | Built-in MCP server (`diffsect mcp`) + `SKILL.md` |

## Using with coding agents

### MCP server

`diffsect` includes a stdio MCP server with no extra dependencies. Add it to your Claude Code (`~/.claude.json` or `.mcp.json`), OpenCode, or Codex config:

```json
{
  "mcpServers": {
    "diffsect": {
      "command": "diffsect",
      "args": ["mcp"]
    }
  }
}
```

It exposes two tools:
- `inspect_diff`: lists files and hunks as compact JSON without dumping the full diff into context.
- `bisect_diff`: runs parallel hunk bisection against a test command and returns the culprit hunk(s), clean-rest verification status, and a revert patch.

### Agent skill

Install the included `SKILL.md` (defaults to `~/.claude/skills/diffsect/SKILL.md`):

```bash
diffsect install-skill
```

## How it works

1. **Diff parsing and patch synthesis (`src/diff.rs`):** Parses a unified diff into individual hunks (including new, deleted, and binary files). Dropping an earlier hunk shifts line numbers for later hunks in the same file, so `diffsect` recalculates hunk header offsets from cumulative line deltas before passing subset patches to `git apply`. `--revert-culprit` builds an exact forward patch against your current working tree so only the culprit hunks are removed.
2. **Temporary worktree pool (`src/git.rs`):** Creates a small pool of detached `git worktree` directories in a temp folder and reuses them across worker threads. All worktrees are removed and pruned automatically on exit.
3. **3-state parallel delta debugging (`src/ddmin.rs`, `src/runner.rs`):**
   - Runs the base commit (empty diff) and full diff in parallel up front to verify `PASS` -> `FAIL`.
   - Splitting coupled hunks often triggers `SyntaxError`, `NameError`, `error[E...]`, or missing imports. When the full diff failed on a real test assertion, intermediate probes that hit syntax/compile errors or timeouts are marked `UNRESOLVED` instead of `FAIL`, so broken splits do not mislead the search.
   - If the full diff itself fails with a syntax or compile error, that filter turns off automatically so you can bisect compile errors too.
   - Every evaluated subset is memoized and chunks are probed in parallel batches.
4. **Clean-rest check:** After isolating the culprit hunk(s), `diffsect` runs one final probe with every *other* hunk applied. If it passes, you know removing just the culprit fixes the suite while keeping the rest of the diff intact.

## License

MIT. See [LICENSE](LICENSE).
