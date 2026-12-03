use clap::{Args, Parser, Subcommand};
use std::path::PathBuf;

#[derive(Debug, Parser)]
#[command(
    name = "diffsect",
    version,
    about = "Git bisect for hunks — parallel 3-state delta debugging for failing diffs and coding agents",
    long_about = "Isolate the exact breaking hunk(s) inside an uncommitted diff, PR branch, or patch file.\n\
                  Runs parallel delta debugging (ddmin) across isolated git worktrees without touching your working tree."
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Option<Subcommands>,

    #[command(flatten)]
    pub run: RunArgs,
}

#[derive(Debug, Subcommand)]
pub enum Subcommands {
    /// List all parsed hunks in the current diff without running tests
    List(DiffSelectArgs),

    /// Run a self-contained 12-hunk multi-file demo in a temporary repo
    Demo {
        /// Number of parallel worktree workers
        #[arg(short = 'j', long, default_value_t = 4)]
        jobs: usize,
    },

    /// Start a stdio Model Context Protocol (MCP) server for Claude Code, OpenCode, and Codex
    Mcp,

    /// Install or print the drop-in agent skill (SKILL.md) for Claude Code / OpenCode / Codex
    InstallSkill {
        /// Print SKILL.md to stdout instead of writing to disk
        #[arg(long)]
        stdout: bool,

        /// Custom target directory (defaults to ~/.claude/skills/diffsect)
        #[arg(long)]
        dir: Option<PathBuf>,
    },
}

#[derive(Debug, Args, Clone, Default)]
pub struct DiffSelectArgs {
    /// Path to target git repository (defaults to current directory)
    #[arg(short = 'C', long = "repo")]
    pub repo: Option<PathBuf>,

    /// Bisect only staged changes (`git diff --cached`)
    #[arg(long, conflicts_with_all = ["range", "patch"])]
    pub staged: bool,

    /// Bisect a commit range, e.g. `main..HEAD`
    #[arg(long, value_name = "BASE..HEAD", conflicts_with_all = ["staged", "patch"])]
    pub range: Option<String>,

    /// Bisect an external unified diff / patch file
    #[arg(long, value_name = "FILE", conflicts_with_all = ["staged", "range"])]
    pub patch: Option<PathBuf>,

    /// Base revision when using --patch (defaults to HEAD)
    #[arg(long, default_value = "HEAD")]
    pub base: String,

    /// Include untracked files when bisecting the working tree
    #[arg(long)]
    pub include_untracked: bool,

    /// Split into finest-grained line-group hunks (`git diff -U0`, `git apply --unidiff-zero`)
    #[arg(long)]
    pub fine: bool,
}

#[derive(Debug, Args, Clone)]
pub struct RunArgs {
    /// Test command to execute in each isolated worktree (e.g. "pytest tests/test_auth.py")
    #[arg(value_name = "TEST_CMD")]
    pub test_cmd: Option<String>,

    #[command(flatten)]
    pub select: DiffSelectArgs,

    /// Number of parallel git worktrees (defaults to min(CPUs, 4))
    #[arg(short = 'j', long)]
    pub jobs: Option<usize>,

    /// Per-probe timeout in seconds
    #[arg(short = 't', long, default_value_t = 60)]
    pub timeout: u64,

    /// Regex that failing test output must match (other non-zero exits become UNRESOLVED)
    #[arg(short = 'm', long = "fail-match", value_name = "REGEX")]
    pub fail_match: Option<String>,

    /// Exit codes to treat as UNRESOLVED (comma-separated, e.g. 2,125)
    #[arg(long = "unresolved-exit", value_delimiter = ',')]
    pub unresolved_exit: Vec<i32>,

    /// Disable built-in syntax/compile error heuristics for UNRESOLVED classification
    #[arg(long)]
    pub no_heuristics: bool,

    /// Iteratively peel off all independent culprit hunk sets if multiple bugs exist
    #[arg(long)]
    pub all: bool,

    /// Symlink additional gitignored directories into each worktree (repeatable)
    #[arg(long = "symlink", value_name = "REL_PATH")]
    pub symlinks: Vec<String>,

    /// Disable automatic symlinking of gitignored runtime dirs (node_modules, .venv, venv)
    #[arg(long)]
    pub no_auto_symlink: bool,

    /// Emit machine-readable JSON report to stdout
    #[arg(long)]
    pub json: bool,

    /// Write the minimal culprit patch to a file
    #[arg(long = "export-culprit", value_name = "FILE")]
    pub export_culprit: Option<PathBuf>,

    /// Write a forward patch that removes ONLY the culprit hunk(s) from your working tree
    #[arg(long = "export-revert", value_name = "FILE")]
    pub export_revert: Option<PathBuf>,

    /// Surgically revert ONLY the culprit hunk(s) in your working tree (keeps all other edits!)
    #[arg(long)]
    pub revert_culprit: bool,

    /// Check whether --revert-culprit applies cleanly without modifying files
    #[arg(long)]
    pub dry_run: bool,

    /// Suppress progress output on stderr
    #[arg(short = 'q', long)]
    pub quiet: bool,

    /// Disable ANSI colors
    #[arg(long)]
    pub no_color: bool,
}
