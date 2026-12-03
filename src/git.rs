use crate::diff::ParsedDiff;
use crate::runner::{run_test_command, ProbeResult, RunConfig, Verdict};
use std::collections::HashSet;
use std::fmt;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Condvar, Mutex};
use tempfile::TempDir;

#[derive(Debug)]
pub enum GitError {
    Command(String),
    Io(std::io::Error),
}

impl fmt::Display for GitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            GitError::Command(msg) => write!(f, "git error: {}", msg),
            GitError::Io(e) => write!(f, "io error: {}", e),
        }
    }
}

impl std::error::Error for GitError {}

impl From<std::io::Error> for GitError {
    fn from(e: std::io::Error) -> Self {
        GitError::Io(e)
    }
}

#[derive(Debug, Clone)]
pub enum DiffSource {
    WorkingTree { include_untracked: bool },
    Staged,
    Range { base: String, head: String },
    PatchFile { base: String, path: PathBuf },
}

#[derive(Debug, Clone)]
pub struct RepoSnapshot {
    pub repo_root: PathBuf,
    pub base_sha: String,
    pub raw_diff: String,
    pub symlink_dirs: Vec<String>,
    pub unidiff_zero: bool,
}

const DEFAULT_SYMLINK_CANDIDATES: &[&str] = &[
    "node_modules",
    ".venv",
    "venv",
    ".tox",
];

pub fn find_repo_root(start: &Path) -> Result<PathBuf, GitError> {
    let out = git_output(start, &["rev-parse", "--show-toplevel"])?;
    Ok(PathBuf::from(out.trim()))
}

pub fn resolve_rev(repo_root: &Path, rev: &str) -> Result<String, GitError> {
    let out = git_output(repo_root, &["rev-parse", "--verify", rev])?;
    Ok(out.trim().to_string())
}

pub fn snapshot_diff(
    repo_root: &Path,
    source: &DiffSource,
    extra_symlinks: &[String],
    disable_auto_symlinks: bool,
    fine: bool,
) -> Result<RepoSnapshot, GitError> {
    let unified_arg = if fine { "--unified=0" } else { "--unified=3" };
    let (base_ref, raw_diff) = match source {
        DiffSource::WorkingTree { include_untracked } => {
            let mut diff = git_output(repo_root, &["diff", "HEAD", "--no-color", unified_arg])?;
            if *include_untracked {
                let untracked =
                    git_output(repo_root, &["ls-files", "--others", "--exclude-standard"])?;
                for rel in untracked.lines().filter(|l| !l.trim().is_empty()) {
                    let file_diff = synthesize_untracked_file_diff(repo_root, rel, unified_arg)?;
                    if !diff.is_empty() && !diff.ends_with('\n') {
                        diff.push('\n');
                    }
                    diff.push_str(&file_diff);
                }
            }
            ("HEAD".to_string(), diff)
        }
        DiffSource::Staged => {
            let diff = git_output(
                repo_root,
                &["diff", "--cached", "--no-color", unified_arg],
            )?;
            ("HEAD".to_string(), diff)
        }
        DiffSource::Range { base, head } => {
            let diff = git_output(
                repo_root,
                &["diff", base, head, "--no-color", unified_arg],
            )?;
            (base.clone(), diff)
        }
        DiffSource::PatchFile { base, path } => {
            let diff = std::fs::read_to_string(path)?;
            (base.clone(), diff)
        }
    };

    let base_sha = resolve_rev(repo_root, &base_ref)?;
    let symlink_dirs = collect_symlink_dirs(repo_root, extra_symlinks, disable_auto_symlinks);

    Ok(RepoSnapshot {
        repo_root: repo_root.to_path_buf(),
        base_sha,
        raw_diff,
        symlink_dirs,
        unidiff_zero: fine,
    })
}

fn collect_symlink_dirs(
    repo_root: &Path,
    extra_symlinks: &[String],
    disable_auto: bool,
) -> Vec<String> {
    let mut dirs = Vec::new();
    let mut seen = HashSet::new();

    if !disable_auto {
        for cand in DEFAULT_SYMLINK_CANDIDATES {
            let p = repo_root.join(cand);
            if p.exists() && is_git_ignored(repo_root, cand) && seen.insert((*cand).to_string()) {
                dirs.push((*cand).to_string());
            }
        }
    }

    for extra in extra_symlinks {
        let trimmed = extra.trim().trim_end_matches('/');
        if !trimmed.is_empty() && repo_root.join(trimmed).exists() && seen.insert(trimmed.to_string())
        {
            dirs.push(trimmed.to_string());
        }
    }

    dirs
}

fn is_git_ignored(repo_root: &Path, rel: &str) -> bool {
    Command::new("git")
        .current_dir(repo_root)
        .args(["check-ignore", "-q", rel])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn synthesize_untracked_file_diff(
    repo_root: &Path,
    rel: &str,
    unified_arg: &str,
) -> Result<String, GitError> {
    // `git diff --no-index /dev/null <file>` exits with 1 when files differ (normal)
    let output = Command::new("git")
        .current_dir(repo_root)
        .args(["diff", "--no-index", "--no-color", unified_arg, "--", "/dev/null", rel])
        .output()?;

    let raw = String::from_utf8_lossy(&output.stdout).into_owned();
    // Normalize `diff --git a//dev/null b/<rel>` -> `diff --git a/<rel> b/<rel>`
    let mut normalized = String::with_capacity(raw.len());
    for line in raw.lines() {
        if line.starts_with("diff --git ") {
            normalized.push_str(&format!("diff --git a/{0} b/{0}\n", rel));
        } else {
            normalized.push_str(line);
            normalized.push('\n');
        }
    }
    Ok(normalized)
}

pub fn apply_patch_to_repo(
    repo_root: &Path,
    patch: &str,
    check_only: bool,
    unidiff_zero: bool,
) -> Result<(), GitError> {
    if patch.trim().is_empty() {
        return Ok(());
    }
    let mut cmd = Command::new("git");
    cmd.current_dir(repo_root).arg("apply");
    if check_only {
        cmd.arg("--check");
    }
    if unidiff_zero {
        cmd.arg("--unidiff-zero");
    }
    cmd.arg("--whitespace=nowarn")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd.spawn()?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(patch.as_bytes())?;
    }
    let out = child.wait_with_output()?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(GitError::Command(format!(
            "git apply failed: {}",
            stderr.trim()
        )));
    }
    Ok(())
}

pub struct WorktreePool {
    repo_root: PathBuf,
    base_sha: String,
    symlink_dirs: Vec<String>,
    unidiff_zero: bool,
    _temp_dir: TempDir,
    all_worktrees: Vec<PathBuf>,
    available: Mutex<Vec<(usize, PathBuf)>>,
    cvar: Condvar,
}

impl WorktreePool {
    pub fn new(snapshot: &RepoSnapshot, size: usize) -> Result<Self, GitError> {
        let size = size.max(1);
        let temp_dir = tempfile::Builder::new().prefix("diffsect-wt-").tempdir()?;
        let mut all_worktrees = Vec::with_capacity(size);

        for idx in 0..size {
            let wt_path = temp_dir.path().join(format!("slot-{}", idx));
            let wt_str = wt_path.to_string_lossy().into_owned();
            git_output(
                &snapshot.repo_root,
                &["worktree", "add", "--detach", "--quiet", &wt_str, &snapshot.base_sha],
            )?;

            for rel in &snapshot.symlink_dirs {
                create_dir_symlink(&snapshot.repo_root.join(rel), &wt_path.join(rel))?;
            }

            all_worktrees.push(wt_path);
        }

        let indexed: Vec<(usize, PathBuf)> = all_worktrees
            .iter()
            .enumerate()
            .map(|(i, p)| (i, p.clone()))
            .collect();

        Ok(WorktreePool {
            repo_root: snapshot.repo_root.clone(),
            base_sha: snapshot.base_sha.clone(),
            symlink_dirs: snapshot.symlink_dirs.clone(),
            unidiff_zero: snapshot.unidiff_zero,
            _temp_dir: temp_dir,
            available: Mutex::new(indexed),
            all_worktrees,
            cvar: Condvar::new(),
        })
    }

    pub fn evaluate_subset(
        &self,
        parsed: &ParsedDiff,
        subset: &[usize],
        run_cfg: &RunConfig,
    ) -> ProbeResult {
        let (slot_idx, wt_path) = self.acquire();
        let result = self.run_in_worktree(slot_idx, &wt_path, parsed, subset, run_cfg);
        self.release(slot_idx, wt_path);
        result
    }

    fn run_in_worktree(
        &self,
        slot_idx: usize,
        wt_path: &Path,
        parsed: &ParsedDiff,
        subset: &[usize],
        run_cfg: &RunConfig,
    ) -> ProbeResult {
        if let Err(e) = self.reset_worktree(wt_path) {
            return ProbeResult {
                verdict: Verdict::Unresolved(format!("worktree reset failed: {}", e)),
                exit_code: None,
                duration_ms: 0,
                output_tail: e.to_string(),
            };
        }

        if !subset.is_empty() {
            let patch = parsed.synthesize_patch(subset);
            if let Err(e) = apply_patch_to_repo(wt_path, &patch, false, self.unidiff_zero) {
                return ProbeResult {
                    verdict: Verdict::Unresolved(format!("patch apply failed: {}", e)),
                    exit_code: None,
                    duration_ms: 0,
                    output_tail: e.to_string(),
                };
            }
        }

        run_test_command(wt_path, slot_idx, run_cfg)
    }

    fn reset_worktree(&self, wt_path: &Path) -> Result<(), GitError> {
        git_output(wt_path, &["reset", "--hard", "--quiet", &self.base_sha])?;
        // Clean untracked non-ignored files (`git clean -fd`), preserving ignored symlinks
        // such as `node_modules` and `.venv`.
        let mut clean_args = vec!["clean", "-fd", "-q"];
        let excludes: Vec<String> = self
            .symlink_dirs
            .iter()
            .map(|d| format!("-e/{}", d))
            .collect();
        for ex in &excludes {
            clean_args.push(ex);
        }
        git_output(wt_path, &clean_args)?;
        Ok(())
    }

    fn acquire(&self) -> (usize, PathBuf) {
        let mut guard = self.available.lock().unwrap();
        loop {
            if let Some(slot) = guard.pop() {
                return slot;
            }
            guard = self.cvar.wait(guard).unwrap();
        }
    }

    fn release(&self, slot_idx: usize, path: PathBuf) {
        let mut guard = self.available.lock().unwrap();
        guard.push((slot_idx, path));
        self.cvar.notify_one();
    }
}

impl Drop for WorktreePool {
    fn drop(&mut self) {
        for wt in &self.all_worktrees {
            // Remove our symlinks first so git worktree remove doesn't complain
            for rel in &self.symlink_dirs {
                let link_path = wt.join(rel);
                if link_path.symlink_metadata().is_ok() {
                    let _ = std::fs::remove_file(&link_path)
                        .or_else(|_| std::fs::remove_dir(&link_path));
                }
            }
            let wt_str = wt.to_string_lossy().into_owned();
            let _ = Command::new("git")
                .current_dir(&self.repo_root)
                .args(["worktree", "remove", "--force", &wt_str])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
        let _ = Command::new("git")
            .current_dir(&self.repo_root)
            .args(["worktree", "prune"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

fn create_dir_symlink(src: &Path, dst: &Path) -> Result<(), GitError> {
    if dst.exists() || dst.symlink_metadata().is_ok() {
        return Ok(());
    }
    if let Some(parent) = dst.parent() {
        std::fs::create_dir_all(parent)?;
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(src, dst)?;
    }
    #[cfg(windows)]
    {
        if src.is_dir() {
            std::os::windows::fs::symlink_dir(src, dst)?;
        } else {
            std::os::windows::fs::symlink_file(src, dst)?;
        }
    }
    Ok(())
}

pub fn git_output(cwd: &Path, args: &[&str]) -> Result<String, GitError> {
    let out = Command::new("git")
        .current_dir(cwd)
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()?;

    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(GitError::Command(format!(
            "git {} failed: {}",
            args.join(" "),
            stderr.trim()
        )));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}
