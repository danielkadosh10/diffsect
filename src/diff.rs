use serde::Serialize;
use std::collections::BTreeSet;
use std::fmt;

#[derive(Debug, Clone)]
pub enum DiffError {
    Parse(String),
}

impl fmt::Display for DiffError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DiffError::Parse(msg) => write!(f, "diff parse error: {}", msg),
        }
    }
}

impl std::error::Error for DiffError {}

#[derive(Debug, Clone, Serialize)]
pub struct Hunk {
    pub id: usize,
    pub file_idx: usize,
    pub file_path: String,
    pub old_start: usize,
    pub old_count: usize,
    pub new_start: usize,
    pub new_count: usize,
    pub section_header: String,
    pub lines: Vec<String>,
    pub is_file_level: bool,
    pub full_delta_before: isize,
}

impl Hunk {
    pub fn delta(&self) -> isize {
        self.new_count as isize - self.old_count as isize
    }

    pub fn added_lines(&self) -> usize {
        self.lines
            .iter()
            .filter(|l| l.starts_with('+') && !l.starts_with("+++"))
            .count()
    }

    pub fn removed_lines(&self) -> usize {
        self.lines
            .iter()
            .filter(|l| l.starts_with('-') && !l.starts_with("---"))
            .count()
    }

    pub fn summary(&self) -> String {
        if self.is_file_level {
            format!("{} (file-level change)", self.file_path)
        } else if self.section_header.is_empty() {
            format!(
                "{}:L{} (+{}/-{})",
                self.file_path,
                self.new_start.max(1),
                self.added_lines(),
                self.removed_lines()
            )
        } else {
            format!(
                "{}:L{} {} (+{}/-{})",
                self.file_path,
                self.new_start.max(1),
                self.section_header.trim(),
                self.added_lines(),
                self.removed_lines()
            )
        }
    }
}

#[derive(Debug, Clone)]
pub struct FileDiff {
    pub old_path: String,
    pub new_path: String,
    pub header_lines: Vec<String>,
    pub is_new: bool,
    pub is_deleted: bool,
    pub is_binary: bool,
    pub hunk_ids: Vec<usize>,
}

impl FileDiff {
    pub fn display_path(&self) -> &str {
        if self.is_deleted {
            &self.old_path
        } else {
            &self.new_path
        }
    }
}

#[derive(Debug, Clone)]
pub struct ParsedDiff {
    pub files: Vec<FileDiff>,
    pub hunks: Vec<Hunk>,
}

impl ParsedDiff {
    pub fn parse(raw: &str) -> Result<Self, DiffError> {
        let mut files: Vec<FileDiff> = Vec::new();
        let mut hunks: Vec<Hunk> = Vec::new();

        let lines: Vec<&str> = raw.lines().collect();
        let mut i = 0;

        while i < lines.len() {
            let line = lines[i];
            if !line.starts_with("diff --git ") {
                i += 1;
                continue;
            }

            let file_idx = files.len();
            let (mut old_path, mut new_path) = parse_diff_git_header(line)?;
            let mut header_lines = vec![line.to_string()];
            let mut is_new = false;
            let mut is_deleted = false;
            let mut is_binary = false;
            let mut file_hunk_ids = Vec::new();
            let mut cumulative_delta: isize = 0;

            i += 1;
            // Collect extended header lines until first @@ or next diff --git
            while i < lines.len()
                && !lines[i].starts_with("diff --git ")
                && !lines[i].starts_with("@@ ")
            {
                let hl = lines[i];
                if hl.starts_with("new file mode ") {
                    is_new = true;
                } else if hl.starts_with("deleted file mode ") {
                    is_deleted = true;
                } else if hl.starts_with("Binary files ") || hl.starts_with("GIT binary patch") {
                    is_binary = true;
                } else if let Some(p) = hl.strip_prefix("--- ") {
                    let cleaned = strip_git_prefix(p, "a/");
                    if cleaned == "/dev/null" {
                        is_new = true;
                    } else {
                        old_path = cleaned;
                    }
                } else if let Some(p) = hl.strip_prefix("+++ ") {
                    let cleaned = strip_git_prefix(p, "b/");
                    if cleaned == "/dev/null" {
                        is_deleted = true;
                    } else {
                        new_path = cleaned;
                    }
                }
                header_lines.push(hl.to_string());
                i += 1;
            }

            let display_path = if is_deleted {
                old_path.clone()
            } else {
                new_path.clone()
            };

            // Parse all @@ hunks for this file
            while i < lines.len() && lines[i].starts_with("@@ ") {
                let (old_start, old_count, new_start, new_count, section_header) =
                    parse_hunk_header(lines[i])?;
                i += 1;

                let mut body = Vec::new();
                while i < lines.len()
                    && !lines[i].starts_with("diff --git ")
                    && !lines[i].starts_with("@@ ")
                {
                    let bl = lines[i];
                    if bl.starts_with(' ')
                        || bl.starts_with('+')
                        || bl.starts_with('-')
                        || bl.starts_with('\\')
                    {
                        body.push(bl.to_string());
                    } else if bl.is_empty() {
                        // Some diff generators emit blank line for empty context line
                        body.push(" ".to_string());
                    } else {
                        break;
                    }
                    i += 1;
                }

                let id = hunks.len();
                let hunk = Hunk {
                    id,
                    file_idx,
                    file_path: display_path.clone(),
                    old_start,
                    old_count,
                    new_start,
                    new_count,
                    section_header,
                    lines: body,
                    is_file_level: false,
                    full_delta_before: cumulative_delta,
                };
                cumulative_delta += hunk.delta();
                file_hunk_ids.push(id);
                hunks.push(hunk);
            }

            // If file had no @@ hunks (e.g. empty new file, deleted empty file, mode change, rename, binary),
            // represent it as one atomic file-level hunk.
            if file_hunk_ids.is_empty() {
                let id = hunks.len();
                hunks.push(Hunk {
                    id,
                    file_idx,
                    file_path: display_path.clone(),
                    old_start: 0,
                    old_count: 0,
                    new_start: 0,
                    new_count: 0,
                    section_header: String::new(),
                    lines: Vec::new(),
                    is_file_level: true,
                    full_delta_before: 0,
                });
                file_hunk_ids.push(id);
            }

            files.push(FileDiff {
                old_path,
                new_path,
                header_lines,
                is_new,
                is_deleted,
                is_binary,
                hunk_ids: file_hunk_ids,
            });
        }

        Ok(ParsedDiff { files, hunks })
    }

    pub fn hunk_count(&self) -> usize {
        self.hunks.len()
    }

    pub fn file_count(&self) -> usize {
        self.files.len()
    }

    pub fn get_hunk(&self, id: usize) -> &Hunk {
        &self.hunks[id]
    }

    /// Synthesize a valid unified diff containing ONLY the selected hunk IDs,
    /// recalculated against the base tree so `git apply` succeeds cleanly.
    pub fn synthesize_patch(&self, selected: &[usize]) -> String {
        let selected_set: BTreeSet<usize> = selected.iter().copied().collect();
        let mut out = String::new();

        for file in &self.files {
            let active_ids: Vec<usize> = file
                .hunk_ids
                .iter()
                .copied()
                .filter(|id| selected_set.contains(id))
                .collect();

            if active_ids.is_empty() {
                continue;
            }

            for hl in &file.header_lines {
                out.push_str(hl);
                out.push('\n');
            }

            let mut selected_delta_before: isize = 0;
            for id in active_ids {
                let hunk = &self.hunks[id];
                if hunk.is_file_level {
                    continue;
                }

                let adj_new_start =
                    hunk.new_start as isize - hunk.full_delta_before + selected_delta_before;
                let adj_new_start = adj_new_start.max(0) as usize;

                out.push_str(&format_hunk_header(
                    hunk.old_start,
                    hunk.old_count,
                    adj_new_start,
                    hunk.new_count,
                    &hunk.section_header,
                ));
                out.push('\n');

                for line in &hunk.lines {
                    out.push_str(line);
                    out.push('\n');
                }

                selected_delta_before += hunk.delta();
            }
        }

        out
    }

    /// Synthesize a forward patch that, when applied to the FULL modified tree
    /// (where all hunks are present), removes ONLY `culprit_ids` while keeping
    /// all other hunks intact.
    pub fn synthesize_revert_patch(&self, culprit_ids: &[usize]) -> Result<String, DiffError> {
        let culprit_set: BTreeSet<usize> = culprit_ids.iter().copied().collect();
        let mut out = String::new();

        for file in &self.files {
            let revert_ids: Vec<usize> = file
                .hunk_ids
                .iter()
                .copied()
                .filter(|id| culprit_set.contains(id))
                .collect();

            if revert_ids.is_empty() {
                continue;
            }

            if file.is_binary {
                return Err(DiffError::Parse(format!(
                    "cannot synthesize text revert patch for binary file {}",
                    file.display_path()
                )));
            }

            let all_selected = revert_ids.len() == file.hunk_ids.len();

            if file.is_new && all_selected {
                out.push_str(&format!("diff --git a/{0} b/{0}\n", file.new_path));
                if let Some(mode) = find_mode_value(&file.header_lines, "new file mode ") {
                    out.push_str(&format!("deleted file mode {}\n", mode));
                } else {
                    out.push_str("deleted file mode 100644\n");
                }
                out.push_str(&format!("--- a/{}\n", file.new_path));
                out.push_str("+++ /dev/null\n");
            } else if file.is_deleted && all_selected {
                out.push_str(&format!("diff --git a/{0} b/{0}\n", file.old_path));
                if let Some(mode) = find_mode_value(&file.header_lines, "deleted file mode ") {
                    out.push_str(&format!("new file mode {}\n", mode));
                } else {
                    out.push_str("new file mode 100644\n");
                }
                out.push_str("--- /dev/null\n");
                out.push_str(&format!("+++ b/{}\n", file.old_path));
            } else {
                let path = file.display_path();
                out.push_str(&format!("diff --git a/{0} b/{0}\n", path));
                out.push_str(&format!("--- a/{}\n", path));
                out.push_str(&format!("+++ b/{}\n", path));
            }

            let mut removed_delta_before: isize = 0;
            for id in revert_ids {
                let hunk = &self.hunks[id];
                if hunk.is_file_level {
                    continue;
                }

                // In the full tree, this hunk starts at `hunk.new_start` with `hunk.new_count` lines.
                // After reverting prior culprit hunks (and keeping non-culprit hunks),
                // its target start is `hunk.old_start + (full_delta_before - removed_delta_before)`.
                let kept_delta_before = hunk.full_delta_before - removed_delta_before;
                let rev_new_start = (hunk.old_start as isize + kept_delta_before).max(0) as usize;

                out.push_str(&format_hunk_header(
                    hunk.new_start,
                    hunk.new_count,
                    rev_new_start,
                    hunk.old_count,
                    &hunk.section_header,
                ));
                out.push('\n');

                for line in invert_hunk_lines(&hunk.lines) {
                    out.push_str(&line);
                    out.push('\n');
                }

                removed_delta_before += hunk.delta();
            }
        }

        Ok(out)
    }
}

fn invert_hunk_lines(lines: &[String]) -> Vec<String> {
    // In unified diff, deletions ('-') must precede additions ('+') within a contiguous change block
    // for maximum compatibility with `git apply`.
    // When swapping '+' -> '-' and '-' -> '+', reorder contiguous (-/+) blocks so the new '-' come first.
    let mut result = Vec::with_capacity(lines.len());
    let mut i = 0;
    while i < lines.len() {
        let l = &lines[i];
        if l.starts_with(' ') {
            result.push(l.clone());
            i += 1;
            if i < lines.len() && lines[i].starts_with('\\') {
                result.push(lines[i].clone());
                i += 1;
            }
        } else if l.starts_with('-') || l.starts_with('+') {
            let mut old_dels: Vec<String> = Vec::new(); // will become '+'
            let mut old_adds: Vec<String> = Vec::new(); // will become '-'
            while i < lines.len() && (lines[i].starts_with('-') || lines[i].starts_with('+')) {
                let cur = &lines[i];
                if let Some(rest) = cur.strip_prefix('-') {
                    old_dels.push(format!("+{}", rest));
                    i += 1;
                    if i < lines.len() && lines[i].starts_with('\\') {
                        old_dels.push(lines[i].clone());
                        i += 1;
                    }
                } else if let Some(rest) = cur.strip_prefix('+') {
                    old_adds.push(format!("-{}", rest));
                    i += 1;
                    if i < lines.len() && lines[i].starts_with('\\') {
                        old_adds.push(lines[i].clone());
                        i += 1;
                    }
                }
            }
            // New deletions ('-' from old '+') first, then new additions ('+' from old '-')
            result.extend(old_adds);
            result.extend(old_dels);
        } else {
            result.push(l.clone());
            i += 1;
        }
    }
    result
}

fn find_mode_value<'a>(headers: &'a [String], prefix: &str) -> Option<&'a str> {
    headers
        .iter()
        .find_map(|h| h.strip_prefix(prefix).map(|v| v.trim()))
}

fn format_hunk_header(
    old_start: usize,
    old_count: usize,
    new_start: usize,
    new_count: usize,
    section_header: &str,
) -> String {
    if section_header.is_empty() {
        format!(
            "@@ -{},{} +{},{} @@",
            old_start, old_count, new_start, new_count
        )
    } else {
        format!(
            "@@ -{},{} +{},{} @@{}",
            old_start, old_count, new_start, new_count, section_header
        )
    }
}

fn strip_git_prefix(raw: &str, prefix: &str) -> String {
    let trimmed = raw.split('\t').next().unwrap_or(raw).trim();
    let unquoted = trimmed
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .unwrap_or(trimmed);
    unquoted
        .strip_prefix(prefix)
        .unwrap_or(unquoted)
        .to_string()
}

fn parse_diff_git_header(line: &str) -> Result<(String, String), DiffError> {
    let rest = line
        .strip_prefix("diff --git ")
        .ok_or_else(|| DiffError::Parse(format!("invalid diff header: {}", line)))?;

    // Handle standard "a/foo b/bar" and quoted paths
    let parts: Vec<&str> = rest.splitn(2, " b/").collect();
    if parts.len() == 2 {
        let old_p = strip_git_prefix(parts[0], "a/");
        let new_p = strip_git_prefix(parts[1], "b/");
        return Ok((old_p, new_p));
    }

    let tokens: Vec<&str> = rest.split_whitespace().collect();
    if tokens.len() >= 2 {
        return Ok((
            strip_git_prefix(tokens[0], "a/"),
            strip_git_prefix(tokens[1], "b/"),
        ));
    }

    Err(DiffError::Parse(format!(
        "could not extract file paths from: {}",
        line
    )))
}

fn parse_hunk_header(line: &str) -> Result<(usize, usize, usize, usize, String), DiffError> {
    let after_open = line
        .strip_prefix("@@ ")
        .ok_or_else(|| DiffError::Parse(format!("invalid hunk header: {}", line)))?;

    let close_idx = after_open
        .find(" @@")
        .ok_or_else(|| DiffError::Parse(format!("missing closing @@ in: {}", line)))?;

    let ranges = &after_open[..close_idx];
    let section_header = after_open[close_idx + 3..].to_string();

    let mut parts = ranges.split_whitespace();
    let old_part = parts
        .next()
        .and_then(|s| s.strip_prefix('-'))
        .ok_or_else(|| DiffError::Parse(format!("missing old range in: {}", line)))?;
    let new_part = parts
        .next()
        .and_then(|s| s.strip_prefix('+'))
        .ok_or_else(|| DiffError::Parse(format!("missing new range in: {}", line)))?;

    let (old_start, old_count) = parse_range(old_part)?;
    let (new_start, new_count) = parse_range(new_part)?;

    Ok((old_start, old_count, new_start, new_count, section_header))
}

fn parse_range(spec: &str) -> Result<(usize, usize), DiffError> {
    if let Some((s, c)) = spec.split_once(',') {
        let start = s
            .parse::<usize>()
            .map_err(|e| DiffError::Parse(format!("bad line start '{}': {}", s, e)))?;
        let count = c
            .parse::<usize>()
            .map_err(|e| DiffError::Parse(format!("bad line count '{}': {}", c, e)))?;
        Ok((start, count))
    } else {
        let start = spec
            .parse::<usize>()
            .map_err(|e| DiffError::Parse(format!("bad line start '{}': {}", spec, e)))?;
        Ok((start, 1))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_multi_hunk_and_recalculates_offsets() {
        let raw = "\
diff --git a/app.py b/app.py
index 1111111..2222222 100644
--- a/app.py
+++ b/app.py
@@ -2,0 +3,2 @@ def top():
+a = 1
+b = 2
@@ -10,2 +12,2 @@ def mid():
-x = 1
+x = 99
 y = 2
";
        let parsed = ParsedDiff::parse(raw).unwrap();
        assert_eq!(parsed.file_count(), 1);
        assert_eq!(parsed.hunk_count(), 2);

        // Selecting ONLY hunk 1 should shift its new_start from 12 back to 10
        let sub = parsed.synthesize_patch(&[1]);
        assert!(sub.contains("@@ -10,2 +10,2 @@ def mid():"), "got:\n{}", sub);
        assert!(!sub.contains("a = 1"));

        // Selecting BOTH hunks preserves original new_start = 12
        let full = parsed.synthesize_patch(&[0, 1]);
        assert!(full.contains("@@ -2,0 +3,2 @@ def top():"));
        assert!(full.contains("@@ -10,2 +12,2 @@ def mid():"));

        // Reverting ONLY hunk 1 from full tree keeps hunk 0's +2 shift -> -12,2 +12,2
        let rev1 = parsed.synthesize_revert_patch(&[1]).unwrap();
        assert!(
            rev1.contains("@@ -12,2 +12,2 @@ def mid():"),
            "got:\n{}",
            rev1
        );
        assert!(rev1.contains("-x = 99\n+x = 1\n"));

        // Reverting BOTH hunks restores base line numbers
        let rev_all = parsed.synthesize_revert_patch(&[0, 1]).unwrap();
        assert!(
            rev_all.contains("@@ -3,2 +2,0 @@ def top():"),
            "got:\n{}",
            rev_all
        );
        assert!(
            rev_all.contains("@@ -12,2 +10,2 @@ def mid():"),
            "got:\n{}",
            rev_all
        );
    }
}
