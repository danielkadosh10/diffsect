use crate::ddmin::{bisect, BisectOptions};
use crate::diff::ParsedDiff;
use crate::git::{find_repo_root, snapshot_diff, DiffSource, WorktreePool};
use crate::output::build_json_report;
use crate::runner::{detect_build_or_syntax_error, RunConfig};
use regex::Regex;
use serde_json::{json, Value};
use std::io::{self, BufRead, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

const PROTOCOL_VERSION: &str = "2024-11-05";

pub fn serve_stdio() -> Result<(), Box<dyn std::error::Error>> {
    let stdin = io::stdin();
    let mut stdout = io::stdout();

    for line_res in stdin.lock().lines() {
        let line = line_res?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        let req: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(e) => {
                let err = json!({
                    "jsonrpc": "2.0",
                    "id": Value::Null,
                    "error": { "code": -32700, "message": format!("Parse error: {}", e) }
                });
                writeln!(stdout, "{}", err)?;
                stdout.flush()?;
                continue;
            }
        };

        let id = req.get("id").cloned();
        let method = req.get("method").and_then(|m| m.as_str()).unwrap_or("");

        // JSON-RPC notifications have no id and expect no response
        if id.is_none() {
            continue;
        }
        let id = id.unwrap();

        let response = match method {
            "initialize" => json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "protocolVersion": PROTOCOL_VERSION,
                    "capabilities": {
                        "tools": {}
                    },
                    "serverInfo": {
                        "name": "diffsect",
                        "version": env!("CARGO_PKG_VERSION")
                    }
                }
            }),
            "ping" => json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {}
            }),
            "tools/list" => json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "tools": [
                        {
                            "name": "inspect_diff",
                            "description": "List all files and hunks in the current git diff (compact structured summary without running tests).",
                            "inputSchema": {
                                "type": "object",
                                "properties": {
                                    "repo": { "type": "string", "description": "Path to git repository (defaults to current working directory)." },
                                    "staged": { "type": "boolean", "description": "Inspect staged changes only." },
                                    "range": { "type": "string", "description": "Optional commit range like main..HEAD." },
                                    "include_untracked": { "type": "boolean", "description": "Include untracked files." },
                                    "fine": { "type": "boolean", "description": "Split into finest line-group hunks (-U0)." }
                                }
                            }
                        },
                        {
                            "name": "bisect_diff",
                            "description": "Run parallel 3-state delta debugging (ddmin) in isolated git worktrees to isolate the exact culprit hunk(s) breaking a test command, without mutating the working tree.",
                            "inputSchema": {
                                "type": "object",
                                "required": ["test_cmd"],
                                "properties": {
                                    "test_cmd": { "type": "string", "description": "Shell command that exits 0 on pass and non-zero on failure (e.g. 'pytest tests/test_auth.py')." },
                                    "repo": { "type": "string", "description": "Path to git repository (defaults to current working directory)." },
                                    "staged": { "type": "boolean", "description": "Bisect staged changes only." },
                                    "range": { "type": "string", "description": "Optional commit range like main..HEAD." },
                                    "include_untracked": { "type": "boolean", "description": "Include untracked files." },
                                    "fail_match": { "type": "string", "description": "Optional regex that failing output must match; non-matching failures become UNRESOLVED." },
                                    "jobs": { "type": "integer", "description": "Number of parallel git worktrees (default 4)." },
                                    "timeout_secs": { "type": "integer", "description": "Per-probe timeout in seconds (default 60)." },
                                    "find_all": { "type": "boolean", "description": "Find all independent culprit sets if multiple bugs exist." },
                                    "fine": { "type": "boolean", "description": "Split into finest line-group hunks (-U0)." }
                                }
                            }
                        }
                    ]
                }
            }),
            "tools/call" => handle_tool_call(&id, req.get("params").unwrap_or(&Value::Null)),
            _ => json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": {
                    "code": -32601,
                    "message": format!("Method not found: {}", method)
                }
            }),
        };

        writeln!(stdout, "{}", response)?;
        stdout.flush()?;
    }

    Ok(())
}

fn handle_tool_call(id: &Value, params: &Value) -> Value {
    let name = params.get("name").and_then(|n| n.as_str()).unwrap_or("");
    let args = params.get("arguments").cloned().unwrap_or_else(|| json!({}));

    let result = match name {
        "inspect_diff" => call_inspect_diff(&args),
        "bisect_diff" => call_bisect_diff(&args),
        _ => Err(format!("Unknown tool: {}", name)),
    };

    match result {
        Ok(text) => json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "content": [{ "type": "text", "text": text }],
                "isError": false
            }
        }),
        Err(msg) => json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "content": [{ "type": "text", "text": msg }],
                "isError": true
            }
        }),
    }
}

fn resolve_source(args: &Value) -> Result<(PathBuf, DiffSource), String> {
    let start = args
        .get("repo")
        .and_then(|v| v.as_str())
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));

    let repo_root = find_repo_root(&start).map_err(|e| e.to_string())?;

    let source = if let Some(range) = args.get("range").and_then(|v| v.as_str()) {
        let (base, head) = parse_range_arg(range)?;
        DiffSource::Range { base, head }
    } else if args.get("staged").and_then(|v| v.as_bool()).unwrap_or(false) {
        DiffSource::Staged
    } else {
        DiffSource::WorkingTree {
            include_untracked: args
                .get("include_untracked")
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
        }
    };

    Ok((repo_root, source))
}

fn parse_range_arg(range: &str) -> Result<(String, String), String> {
    if let Some((a, b)) = range.split_once("...") {
        Ok((a.to_string(), b.to_string()))
    } else if let Some((a, b)) = range.split_once("..") {
        Ok((a.to_string(), b.to_string()))
    } else {
        Err(format!("invalid range '{}': expected BASE..HEAD", range))
    }
}

fn call_inspect_diff(args: &Value) -> Result<String, String> {
    let (repo_root, source) = resolve_source(args)?;
    let fine = args.get("fine").and_then(|v| v.as_bool()).unwrap_or(false);
    let snapshot =
        snapshot_diff(&repo_root, &source, &[], false, fine).map_err(|e| e.to_string())?;
    let parsed = ParsedDiff::parse(&snapshot.raw_diff).map_err(|e| e.to_string())?;

    let hunks: Vec<Value> = parsed
        .hunks
        .iter()
        .map(|h| {
            json!({
                "id": h.id + 1,
                "file": h.file_path,
                "old_start": h.old_start,
                "new_start": h.new_start,
                "section": h.section_header.trim(),
                "added": h.added_lines(),
                "removed": h.removed_lines(),
            })
        })
        .collect();

    let payload = json!({
        "repo_root": snapshot.repo_root,
        "base_sha": snapshot.base_sha,
        "total_files": parsed.file_count(),
        "total_hunks": parsed.hunk_count(),
        "hunks": hunks,
    });

    serde_json::to_string_pretty(&payload).map_err(|e| e.to_string())
}

fn call_bisect_diff(args: &Value) -> Result<String, String> {
    let test_cmd = args
        .get("test_cmd")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "missing required argument: test_cmd".to_string())?
        .to_string();

    let (repo_root, source) = resolve_source(args)?;
    let fine = args.get("fine").and_then(|v| v.as_bool()).unwrap_or(false);
    let snapshot =
        snapshot_diff(&repo_root, &source, &[], false, fine).map_err(|e| e.to_string())?;
    let parsed = ParsedDiff::parse(&snapshot.raw_diff).map_err(|e| e.to_string())?;

    if parsed.hunk_count() == 0 {
        return Err("No hunks found in diff.".to_string());
    }

    let fail_match = match args.get("fail_match").and_then(|v| v.as_str()) {
        Some(pat) => Some(Regex::new(pat).map_err(|e| format!("invalid fail_match regex: {}", e))?),
        None => None,
    };

    let jobs = args
        .get("jobs")
        .and_then(|v| v.as_u64())
        .map(|v| v as usize)
        .unwrap_or(4)
        .max(1);

    let timeout_secs = args
        .get("timeout_secs")
        .and_then(|v| v.as_u64())
        .unwrap_or(60);

    let find_all = args
        .get("find_all")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    let pool = WorktreePool::new(&snapshot, jobs.min(parsed.hunk_count().max(2)))
        .map_err(|e| e.to_string())?;

    let baseline_has_build_error = AtomicBool::new(false);
    let total = parsed.hunk_count();

    let report = bisect(
        total,
        &BisectOptions { jobs, find_all },
        &|subset| {
            let is_full = subset.len() == total;
            let cfg = RunConfig {
                cmd: test_cmd.clone(),
                timeout_secs,
                fail_match: fail_match.clone(),
                unresolved_exit_codes: vec![],
                auto_heuristics: !is_full,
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
        &|_| {},
    )
    .map_err(|e| e.to_string())?;

    let json_report = build_json_report(&parsed, &report);
    serde_json::to_string_pretty(&json_report).map_err(|e| e.to_string())
}
