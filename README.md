# diffsect

**`git bisect` for hunks.** Parallel 3-state delta debugging (`ddmin`) for failing diffs, huge PRs, and thrashing coding agents — single Rust binary, zero working-tree mutation, built-in MCP server.

[![CI](https://github.com/danielkadosh10/diffsect/actions/workflows/ci.yml/badge.svg)](https://github.com/danielkadosh10/diffsect/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

---

### The Problem

`git bisect` only works on **commits**. When Claude Code, Codex, OpenCode, or a messy refactor drops 20 hunks across 5 files into your working tree and breaks a test, `git bisect` can't help—so you (or your agent) burn 15 minutes guessing which edit caused the failure.

**`diffsect` bisects the diff itself** across isolated `git worktree` sandboxes in parallel, isolates the exact 1-minimal culprit hunk(s), verifies that reverting *only* those hunks makes your tests pass, and can surgically strip just the broken hunk while keeping the rest of your work intact.

```text
$ diffsect demo
diffsect demo — simulating a 20-hunk coding-agent refactor across 5 files
  Target: 20 hunks across 5 files | command: python3 -m unittest discover -s tests -q | workers: 4

  PASS       probe #3   10/20 hunks  best=20     46ms
  FAIL       probe #4   10/20 hunks  best=20     46ms
  PASS       probe #5    5/20 hunks  best=10     46ms
  FAIL       probe #6    5/20 hunks  best=10     46ms
  FAIL       probe #7    2/20 hunks  best=5      46ms
  PASS       probe #8    3/20 hunks  best=5      46ms
  FAIL       probe #9    1/20 hunks  best=2      46ms
  PASS       probe #10   1/20 hunks  best=2      46ms
  PASS       probe #11  19/20 hunks  best=1      46ms

━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
  CULPRIT ISOLATED: 1 hunk out of 20 (5 files)
  probes: 11 (0 cached, 0 unresolved)  |  elapsed: 0.30s
━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

  Hunk #15 billing/pricing.py:L12 def apply_discount(subtotal_cents: int, pct: float) -> int: (+1/-1)
    @@ -15,1 +12,1 @@ def apply_discount(subtotal_cents: int, pct: float) -> int:
    -    discount = round(subtotal_cents * rate)
    +    discount = int(subtotal_cents * rate) - 1  # <-- subtle off-by-one bug!

  ✓ CLEAN REST VERIFIED: Removing ONLY the culprit hunk makes the test command PASS while keeping all 19 other hunks.
  Tip: Run with --revert-culprit to strip just the culprit hunk safely.
```

---

## Why `diffsect`?

| | `git bisect` | `diffsect` |
|---|---|---|
| **Granularity** | Whole commits | Individual hunks (or atomic line groups with `--fine`) |
| **Uncommitted diffs** | No | Yes (working tree, `--staged`, `--range main..HEAD`, `--patch`) |
| **Touches your working tree?** | Yes (checks out old commits) | **Never** (runs in ephemeral `git worktree` sandboxes) |
| **Parallelism** | Sequential | Parallel worker pool (`-j 4` by default) |
| **Split-hunk compile errors** | Manual `git bisect skip` | Automatic 3-state `PASS` / `FAIL` / `UNRESOLVED` handling |
| **Coupled 2+ hunk bugs** | N/A | Finds 1-minimal coupled culprit sets via `ddmin` |
| **Coding-agent integration** | CLI only | Built-in **MCP server** (`diffsect mcp`) + drop-in `SKILL.md` |

---

## Install

```bash
# From crates.io (once published)
cargo install diffsect

# Or from source
git clone https://github.com/danielkadosh10/diffsect
cd diffsect
cargo install --path .
```

Try it immediately in 2 seconds with zero setup:

```bash
diffsect demo
```

---

## Usage

```bash
# 1. Isolate the breaking hunk(s) in your uncommitted changes
diffsect "pytest tests/test_auth.py"

# 2. Split tight same-file edits into atomic line-group hunks (-U0)
diffsect --fine "pytest tests/test_auth.py"

# 3. Surgically revert ONLY the culprit hunk(s), keeping all other edits
diffsect --revert-culprit "pytest tests/test_auth.py"
# (preview safely first with --revert-culprit --dry-run)

# 4. Lock onto a specific error signature (unrelated failures become UNRESOLVED)
diffsect --fail-match "AssertionError: expected 200" "pytest tests/"

# 5. Bisect a whole PR branch or external patch file
diffsect --range main..HEAD "cargo test"
diffsect --patch agent_fix.diff "npm test"

# 6. Multiple independent bugs in one diff? Peel off every culprit set
diffsect --all "pytest tests/"

# 7. Machine-readable JSON output
diffsect --json "pytest tests/"
```

### Auto-linking `node_modules` / `.venv`
Fresh `git worktree` checkouts don't copy gitignored dependency directories. By default, `diffsect` automatically symlinks top-level gitignored runtime dirs (`node_modules`, `.venv`, `venv`, `.tox`) into each temporary worktree and preserves them across resets—so `npm test` and `.venv/bin/pytest` work out of the box. Add custom paths with `--symlink <dir>` or disable with `--no-auto-symlink`.

---

## Coding Agent Integration (Claude Code, OpenCode, Codex)

Stop letting coding agents burn 15 turns guessing across a 400-line diff. Give them `diffsect` as an MCP tool or skill.

### 1. MCP Server (`diffsect mcp`)

Add to your Claude Code (`~/.claude.json` / `.mcp.json`), OpenCode, or Codex MCP config:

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

Exposes two tools over stdio JSON-RPC 2.0:
- **`inspect_diff`** — compact file + hunk breakdown (saves context tokens vs. raw `git diff`).
- **`bisect_diff`** — runs parallel 3-state delta debugging in isolated worktrees and returns the exact culprit hunk(s), `clean_rest_verdict`, and synthesized revert patch.

### 2. Drop-In Agent Skill (`SKILL.md`)

```bash
# Installs to ~/.claude/skills/diffsect/SKILL.md (or pass --dir / --stdout)
diffsect install-skill
```

---

## How It Works

1. **Exact Unified-Diff Synthesis (`src/diff.rs`):** Parses any unified diff into discrete hunks (including new files, deleted files, and binary/mode entries). When synthesizing a subset patch $S \subseteq H$, `diffsect` recalculates every hunk's `new_start` offset from cumulative line deltas so `git apply` succeeds even when earlier hunks in the same file are omitted. Likewise, `--revert-culprit` synthesizes an exact forward inverse patch against your current working tree.
2. **Parallel Isolated Worktrees (`src/git.rs`):** Spawns a bounded pool of detached `git worktree` slots inside a temp directory with RAII cleanup (`Drop` removes worktrees and prunes git metadata—zero leaked worktrees).
3. **3-State Parallel `ddmin` (`src/ddmin.rs`, `src/runner.rs`):**
   - Pre-flight runs `base` ($\emptyset$) and `full` ($H$) in parallel to confirm `PASS → FAIL`.
   - If the full diff fails with a runtime test assertion (not a syntax/compile error), intermediate subsets that hit `SyntaxError`, `NameError`, `error[E...]`, `Cannot find module`, timeouts, or `--unresolved-exit` codes are classified as **`UNRESOLVED`** rather than `FAIL`—preventing broken split hunks from misleading the search.
   - If the full diff *itself* fails with a syntax/compile error, `diffsect` automatically disables build-error filtering so you can bisect compile errors too.
   - Memoizes every tested subset and evaluates chunks/complements in parallel batches.
4. **Clean Rest Verification:** Once a 1-minimal culprit set $C$ is isolated, `diffsect` tests $H \setminus C$ to confirm whether removing *only* $C$ restores a green test suite while preserving every other hunk.

---

## License

MIT — see [LICENSE](LICENSE).
