mod cli;
mod ddmin;
mod demo;
mod diff;
mod git;
mod mcp;
mod output;
mod runner;

use clap::Parser;
use cli::{Cli, DiffSelectArgs, RunArgs, Subcommands};
use ddmin::{bisect, BisectError, BisectOptions};
use diff::ParsedDiff;
use git::{apply_patch_to_repo, find_repo_root, snapshot_diff, DiffSource, WorktreePool};
use output::{build_json_report, print_human_report, print_hunk_list, print_progress, Style};
use regex::Regex;
use runner::{detect_build_or_syntax_error, RunConfig};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};

const SKILL_MD: &str = include_str!("../skills/diffsect/SKILL.md");

fn main() -> ExitCode {
    let cli = Cli::parse();

    match cli.command {
        Some(Subcommands::Mcp) => match mcp::serve_stdio() {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("diffsect mcp error: {}", e);
                ExitCode::FAILURE
            }
        },
        Some(Subcommands::Demo { jobs }) => {
            let style = Style::detect(cli.run.no_color);
            match demo::run_demo(jobs, style) {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => {
                    eprintln!("diffsect demo error: {}", e);
                    ExitCode::FAILURE
                }
            }
        }
        Some(Subcommands::List(select)) => {
            let style = Style::detect(cli.run.no_color);
            match run_list(&select, style) {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => {
                    eprintln!("error: {}", e);
                    ExitCode::FAILURE
                }
            }
        }
        Some(Subcommands::InstallSkill { stdout, dir }) => {
            match run_install_skill(stdout, dir) {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => {
                    eprintln!("error: {}", e);
                    ExitCode::FAILURE
                }
            }
        }
        None => run_bisect_cli(&cli.run),
    }
}

fn run_install_skill(stdout: bool, dir: Option<PathBuf>) -> Result<(), String> {
    if stdout {
        print!("{}", SKILL_MD);
        return Ok(());
    }
    let target_dir = match dir {
        Some(d) => d,
        None => {
            let home = std::env::var("HOME")
                .or_else(|_| std::env::var("USERPROFILE"))
                .map_err(|_| "could not determine home directory; pass --dir <PATH>".to_string())?;
            PathBuf::from(home)
                .join(".claude")
                .join("skills")
                .join("diffsect")
        }
    };
    std::fs::create_dir_all(&target_dir).map_err(|e| e.to_string())?;
    let dest = target_dir.join("SKILL.md");
    std::fs::write(&dest, SKILL_MD).map_err(|e| e.to_string())?;
    println!("Installed diffsect skill to {}", dest.display());
    Ok(())
}

fn build_diff_source(select: &DiffSelectArgs) -> Result<(PathBuf, DiffSource), String> {
    let start = select
        .repo
        .clone()
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
    let repo_root = find_repo_root(&start).map_err(|e| e.to_string())?;

    let source = if let Some(ref range) = select.range {
        let (base, head) = if let Some((a, b)) = range.split_once("...") {
            (a.to_string(), b.to_string())
        } else if let Some((a, b)) = range.split_once("..") {
            (a.to_string(), b.to_string())
        } else {
            return Err(format!("invalid --range '{}': expected BASE..HEAD", range));
        };
        DiffSource::Range { base, head }
    } else if let Some(ref path) = select.patch {
        DiffSource::PatchFile {
            base: select.base.clone(),
            path: path.clone(),
        }
    } else if select.staged {
        DiffSource::Staged
    } else {
        DiffSource::WorkingTree {
            include_untracked: select.include_untracked,
        }
    };

    Ok((repo_root, source))
}

fn run_list(select: &DiffSelectArgs, style: Style) -> Result<(), String> {
    let (repo_root, source) = build_diff_source(select)?;
    let snapshot =
        snapshot_diff(&repo_root, &source, &[], true, select.fine).map_err(|e| e.to_string())?;
    let parsed = ParsedDiff::parse(&snapshot.raw_diff).map_err(|e| e.to_string())?;
    if parsed.hunk_count() == 0 {
        println!("No hunks found in diff.");
        return Ok(());
    }
    print_hunk_list(&parsed, style);
    Ok(())
}

fn run_bisect_cli(args: &RunArgs) -> ExitCode {
    let style = Style::detect(args.no_color || args.json);

    let test_cmd = match &args.test_cmd {
        Some(cmd) => cmd.clone(),
        None => {
            eprintln!("error: missing <TEST_CMD>. Example: diffsect \"pytest tests/\"");
            eprintln!("       Or run `diffsect demo` for a 5-second interactive demo.");
            return ExitCode::from(2);
        }
    };

    let (repo_root, source) = match build_diff_source(&args.select) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("error: {}", e);
            return ExitCode::FAILURE;
        }
    };

    let fail_match = match &args.fail_match {
        Some(pat) => match Regex::new(pat) {
            Ok(re) => Some(re),
            Err(e) => {
                eprintln!("error: invalid --fail-match regex: {}", e);
                return ExitCode::from(2);
            }
        },
        None => None,
    };

    let snapshot = match snapshot_diff(
        &repo_root,
        &source,
        &args.symlinks,
        args.no_auto_symlink,
        args.select.fine,
    ) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("error: {}", e);
            return ExitCode::FAILURE;
        }
    };

    let parsed = match ParsedDiff::parse(&snapshot.raw_diff) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("error: {}", e);
            return ExitCode::FAILURE;
        }
    };

    if parsed.hunk_count() == 0 {
        eprintln!("No hunks found in diff. Nothing to bisect.");
        return ExitCode::SUCCESS;
    }

    let default_jobs = std::thread::available_parallelism()
        .map(|n| n.get().min(4))
        .unwrap_or(2);
    let jobs = args.jobs.unwrap_or(default_jobs).max(1);
    let pool_size = jobs.min(parsed.hunk_count().max(2));

    if !args.quiet && !args.json {
        eprintln!(
            "{} {} hunks across {} files | workers: {} | base: {}",
            style.cyan_bold("diffsect"),
            parsed.hunk_count(),
            parsed.file_count(),
            pool_size,
            style.dim(&snapshot.base_sha[..snapshot.base_sha.len().min(8)])
        );
        if !snapshot.symlink_dirs.is_empty() {
            eprintln!(
                "  {}",
                style.dim(&format!(
                    "linked ignored dirs: {}",
                    snapshot.symlink_dirs.join(", ")
                ))
            );
        }
        eprintln!();
    }

    let pool = match WorktreePool::new(&snapshot, pool_size) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("error: failed to initialize git worktree pool: {}", e);
            return ExitCode::FAILURE;
        }
    };

    let baseline_has_build_error = AtomicBool::new(false);
    let total = parsed.hunk_count();
    let auto_heuristics_enabled = !args.no_heuristics;

    let report = match bisect(
        total,
        &BisectOptions {
            jobs: pool_size,
            find_all: args.all,
        },
        &|subset| {
            let is_full = subset.len() == total;
            let cfg = RunConfig {
                cmd: test_cmd.clone(),
                timeout_secs: args.timeout,
                fail_match: fail_match.clone(),
                unresolved_exit_codes: args.unresolved_exit.clone(),
                auto_heuristics: auto_heuristics_enabled && !is_full,
                baseline_has_build_error: baseline_has_build_error.load(Ordering::Relaxed),
            };
            let res = pool.evaluate_subset(&parsed, subset, &cfg);
            if is_full
                && res.verdict.is_fail()
                && detect_build_or_syntax_error(&res.output_tail).is_some()
            {
                baseline_has_build_error.store(true, Ordering::Relaxed);
            }
            res
        },
        &|ev| {
            if !args.quiet && !args.json {
                print_progress(&ev, style);
            }
        },
    ) {
        Ok(r) => r,
        Err(err) => {
            match &err {
                BisectError::BaseAlreadyFails { output_tail, .. }
                | BisectError::FullDiffUnresolved { output_tail, .. } => {
                    eprintln!("{} {}", style.red_bold("error:"), err);
                    if !output_tail.is_empty() {
                        eprintln!("\n{}\n{}", style.dim("--- output tail ---"), output_tail);
                    }
                }
                _ => eprintln!("{} {}", style.red_bold("error:"), err),
            }
            return ExitCode::FAILURE;
        }
    };

    if let Some(ref path) = args.export_culprit {
        let patch = parsed.synthesize_patch(&report.culprit_hunk_ids);
        if let Err(e) = std::fs::write(path, patch) {
            eprintln!("error writing --export-culprit: {}", e);
            return ExitCode::FAILURE;
        }
    }

    if let Some(ref path) = args.export_revert {
        match parsed.synthesize_revert_patch(&report.culprit_hunk_ids) {
            Ok(patch) => {
                if let Err(e) = std::fs::write(path, patch) {
                    eprintln!("error writing --export-revert: {}", e);
                    return ExitCode::FAILURE;
                }
            }
            Err(e) => {
                eprintln!("error synthesizing --export-revert: {}", e);
                return ExitCode::FAILURE;
            }
        }
    }

    if args.json {
        let jr = build_json_report(&parsed, &report);
        match serde_json::to_string_pretty(&jr) {
            Ok(s) => println!("{}", s),
            Err(e) => {
                eprintln!("error serializing json: {}", e);
                return ExitCode::FAILURE;
            }
        }
    } else {
        print_human_report(&parsed, &report, style);
    }

    if args.revert_culprit {
        if !matches!(source, DiffSource::WorkingTree { .. }) {
            eprintln!(
                "error: --revert-culprit only applies to uncommitted working tree diffs (use --export-revert for ranges/patches)"
            );
            return ExitCode::FAILURE;
        }
        match parsed.synthesize_revert_patch(&report.culprit_hunk_ids) {
            Ok(revert_patch) => {
                if let Err(e) =
                    apply_patch_to_repo(&repo_root, &revert_patch, args.dry_run, snapshot.unidiff_zero)
                {
                    eprintln!("error applying culprit revert patch: {}", e);
                    return ExitCode::FAILURE;
                }
                if !args.json {
                    if args.dry_run {
                        println!(
                            "  {} --revert-culprit dry-run succeeded (no files modified).",
                            style.green_bold("✓")
                        );
                    } else {
                        println!(
                            "  {} Reverted {} culprit hunk{} in your working tree; all other edits preserved.",
                            style.green_bold("✓"),
                            report.culprit_hunk_ids.len(),
                            if report.culprit_hunk_ids.len() == 1 { "" } else { "s" }
                        );
                    }
                }
            }
            Err(e) => {
                eprintln!("error: {}", e);
                return ExitCode::FAILURE;
            }
        }
    }

    ExitCode::SUCCESS
}
