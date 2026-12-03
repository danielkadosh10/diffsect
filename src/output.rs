use crate::ddmin::{BisectReport, ProgressEvent};
use crate::diff::ParsedDiff;
use crate::runner::Verdict;
use serde::Serialize;
use std::io::IsTerminal;

#[derive(Debug, Clone, Copy)]
pub struct Style {
    pub color: bool,
}

impl Style {
    pub fn detect(no_color_flag: bool) -> Self {
        let env_no_color = std::env::var_os("NO_COLOR").is_some();
        let is_tty = std::io::stdout().is_terminal() || std::io::stderr().is_terminal();
        Style {
            color: !no_color_flag && !env_no_color && is_tty,
        }
    }

    pub fn bold(&self, s: &str) -> String {
        self.wrap("1", s)
    }
    pub fn dim(&self, s: &str) -> String {
        self.wrap("2", s)
    }
    pub fn red(&self, s: &str) -> String {
        self.wrap("31", s)
    }
    pub fn green(&self, s: &str) -> String {
        self.wrap("32", s)
    }
    pub fn yellow(&self, s: &str) -> String {
        self.wrap("33", s)
    }
    pub fn cyan(&self, s: &str) -> String {
        self.wrap("36", s)
    }
    pub fn red_bold(&self, s: &str) -> String {
        self.wrap("1;31", s)
    }
    pub fn green_bold(&self, s: &str) -> String {
        self.wrap("1;32", s)
    }
    pub fn yellow_bold(&self, s: &str) -> String {
        self.wrap("1;33", s)
    }
    pub fn cyan_bold(&self, s: &str) -> String {
        self.wrap("1;36", s)
    }

    fn wrap(&self, code: &str, s: &str) -> String {
        if self.color {
            format!("\x1b[{}m{}\x1b[0m", code, s)
        } else {
            s.to_string()
        }
    }
}

pub fn print_progress(ev: &ProgressEvent, style: Style) {
    let badge = match &ev.verdict {
        Verdict::Pass => style.green("PASS      "),
        Verdict::Fail => style.red("FAIL      "),
        Verdict::Unresolved(_) => style.yellow("UNRESOLVED"),
    };
    let note = match &ev.verdict {
        Verdict::Unresolved(r) => format!(" {}", style.dim(&format!("({})", r))),
        _ => String::new(),
    };
    eprintln!(
        "  {} probe #{:<3} {:>2}/{:<2} hunks  best={:<2}  {:>5}ms{}",
        badge,
        ev.probe_num,
        ev.subset_len,
        ev.total_hunks,
        ev.current_best_len,
        ev.duration_ms,
        note
    );
}

pub fn print_hunk_list(parsed: &ParsedDiff, style: Style) {
    println!(
        "{} ({} hunks across {} files)",
        style.bold("Parsed Diff"),
        parsed.hunk_count(),
        parsed.file_count()
    );
    for h in &parsed.hunks {
        println!(
            "  {}  {}",
            style.cyan(&format!("[#{:02}]", h.id + 1)),
            h.summary()
        );
    }
}

#[derive(Debug, Serialize)]
pub struct JsonReport<'a> {
    pub total_hunks: usize,
    pub total_files: usize,
    pub culprit_count: usize,
    pub innocent_count: usize,
    pub culprits: Vec<JsonHunk<'a>>,
    pub additional_culprit_sets: Vec<Vec<JsonHunk<'a>>>,
    pub clean_rest_verdict: &'a Verdict,
    pub probes_run: usize,
    pub cache_hits: usize,
    pub unresolved_probes: usize,
    pub elapsed_ms: u64,
    pub culprit_patch: String,
    pub revert_patch: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct JsonHunk<'a> {
    pub id: usize,
    pub file: &'a str,
    pub old_start: usize,
    pub old_count: usize,
    pub new_start: usize,
    pub new_count: usize,
    pub section: &'a str,
    pub added: usize,
    pub removed: usize,
    pub lines: &'a [String],
}

pub fn build_json_report<'a>(
    parsed: &'a ParsedDiff,
    report: &'a BisectReport,
) -> JsonReport<'a> {
    let map_hunk = |id: usize| {
        let h = parsed.get_hunk(id);
        JsonHunk {
            id: h.id + 1,
            file: &h.file_path,
            old_start: h.old_start,
            old_count: h.old_count,
            new_start: h.new_start,
            new_count: h.new_count,
            section: h.section_header.trim(),
            added: h.added_lines(),
            removed: h.removed_lines(),
            lines: &h.lines,
        }
    };

    let culprits: Vec<JsonHunk<'a>> = report
        .culprit_hunk_ids
        .iter()
        .copied()
        .map(map_hunk)
        .collect();

    let additional_culprit_sets: Vec<Vec<JsonHunk<'a>>> = report
        .additional_culprit_sets
        .iter()
        .map(|set| set.iter().copied().map(map_hunk).collect())
        .collect();

    let culprit_patch = parsed.synthesize_patch(&report.culprit_hunk_ids);
    let revert_patch = parsed
        .synthesize_revert_patch(&report.culprit_hunk_ids)
        .ok();

    JsonReport {
        total_hunks: parsed.hunk_count(),
        total_files: parsed.file_count(),
        culprit_count: culprits.len(),
        innocent_count: parsed.hunk_count().saturating_sub(culprits.len()),
        culprits,
        additional_culprit_sets,
        clean_rest_verdict: &report.clean_rest_verdict,
        probes_run: report.probes_run,
        cache_hits: report.cache_hits,
        unresolved_probes: report.unresolved_probes,
        elapsed_ms: report.elapsed_ms,
        culprit_patch,
        revert_patch,
    }
}

pub fn print_human_report(parsed: &ParsedDiff, report: &BisectReport, style: Style) {
    let n_culprits = report.culprit_hunk_ids.len();
    let n_total = parsed.hunk_count();
    let n_innocent = n_total.saturating_sub(n_culprits);

    println!();
    println!(
        "{}",
        style.bold("━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━")
    );
    let headline = if n_culprits == 1 {
        format!(
            "CULPRIT ISOLATED: 1 hunk out of {} ({} files)",
            n_total,
            parsed.file_count()
        )
    } else {
        format!(
            "MINIMAL COUPLED CULPRIT SET: {} hunks out of {} ({} files)",
            n_culprits,
            n_total,
            parsed.file_count()
        )
    };
    println!("  {}", style.red_bold(&headline));
    println!(
        "  {}",
        style.dim(&format!(
            "probes: {} ({} cached, {} unresolved)  |  elapsed: {:.2}s",
            report.probes_run,
            report.cache_hits,
            report.unresolved_probes,
            report.elapsed_ms as f64 / 1000.0
        ))
    );
    println!(
        "{}",
        style.bold("━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━")
    );

    for &id in &report.culprit_hunk_ids {
        print_hunk_block(parsed, id, style);
    }

    if !report.additional_culprit_sets.is_empty() {
        println!();
        println!(
            "{}",
            style.yellow_bold(&format!(
                "Additional independent culprit sets found: {}",
                report.additional_culprit_sets.len()
            ))
        );
        for (idx, set) in report.additional_culprit_sets.iter().enumerate() {
            println!("  {} Set #{}:", style.yellow("•"), idx + 2);
            for &id in set {
                print_hunk_block(parsed, id, style);
            }
        }
    }

    println!();
    match &report.clean_rest_verdict {
        Verdict::Pass => {
            println!(
                "  {} Removing ONLY the culprit hunk{} makes the test command {} while keeping all {} other hunk{}.",
                style.green_bold("✓ CLEAN REST VERIFIED:"),
                if n_culprits == 1 { "" } else { "s" },
                style.green_bold("PASS"),
                n_innocent,
                if n_innocent == 1 { "" } else { "s" },
            );
            println!(
                "  {} Run with {} to strip just the culprit hunk{} safely.",
                style.dim("Tip:"),
                style.cyan("--revert-culprit"),
                if n_culprits == 1 { "" } else { "s" },
            );
        }
        Verdict::Fail => {
            println!(
                "  {} The remaining {} hunks STILL fail without this culprit (multiple independent bugs).",
                style.yellow_bold("! MULTIPLE BUGS:"),
                n_innocent,
            );
            if report.additional_culprit_sets.is_empty() {
                println!(
                    "  {} Re-run with {} to isolate every independent culprit.",
                    style.dim("Tip:"),
                    style.cyan("--all"),
                );
            }
        }
        Verdict::Unresolved(reason) => {
            println!(
                "  {} Removing the culprit leaves the remaining {} hunks UNRESOLVED ({}) — other hunks likely depend on it.",
                style.yellow_bold("? COUPLED REMAINDER:"),
                n_innocent,
                reason,
            );
        }
    }
    println!();
}

fn print_hunk_block(parsed: &ParsedDiff, id: usize, style: Style) {
    let h = parsed.get_hunk(id);
    println!();
    println!(
        "  {} {}",
        style.cyan_bold(&format!("Hunk #{}", h.id + 1)),
        style.bold(&h.summary())
    );
    if h.is_file_level {
        println!("    {}", style.dim("(binary / mode / empty file change)"));
        return;
    }

    let hdr = format!(
        "@@ -{},{} +{},{} @@{}",
        h.old_start, h.old_count, h.new_start, h.new_count, h.section_header
    );
    println!("    {}", style.cyan(&hdr));
    for line in &h.lines {
        if line.starts_with('+') {
            println!("    {}", style.green(line));
        } else if line.starts_with('-') {
            println!("    {}", style.red(line));
        } else {
            println!("    {}", style.dim(line));
        }
    }
}
