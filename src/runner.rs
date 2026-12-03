use regex::Regex;
use serde::Serialize;
use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

#[cfg(unix)]
use std::os::unix::process::CommandExt;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "status", content = "reason", rename_all = "snake_case")]
pub enum Verdict {
    Pass,
    Fail,
    Unresolved(String),
}

impl Verdict {
    pub fn is_pass(&self) -> bool {
        matches!(self, Verdict::Pass)
    }

    pub fn is_fail(&self) -> bool {
        matches!(self, Verdict::Fail)
    }

    pub fn is_unresolved(&self) -> bool {
        matches!(self, Verdict::Unresolved(_))
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ProbeResult {
    pub verdict: Verdict,
    pub exit_code: Option<i32>,
    pub duration_ms: u64,
    pub output_tail: String,
}

#[derive(Debug, Clone)]
pub struct RunConfig {
    pub cmd: String,
    pub timeout_secs: u64,
    pub fail_match: Option<Regex>,
    pub unresolved_exit_codes: Vec<i32>,
    pub auto_heuristics: bool,
    pub baseline_has_build_error: bool,
}

impl RunConfig {
    pub fn classify(&self, exit_code: Option<i32>, timed_out: bool, output: &str) -> Verdict {
        if timed_out {
            return Verdict::Unresolved(format!("timeout after {}s", self.timeout_secs));
        }

        let code = match exit_code {
            Some(0) => return Verdict::Pass,
            Some(c) => c,
            None => return Verdict::Unresolved("terminated by signal".to_string()),
        };

        if self.unresolved_exit_codes.contains(&code) {
            return Verdict::Unresolved(format!("unresolved exit code {}", code));
        }

        if let Some(ref re) = self.fail_match {
            if re.is_match(output) {
                return Verdict::Fail;
            } else {
                return Verdict::Unresolved("output did not match --fail-match".to_string());
            }
        }

        if self.auto_heuristics && !self.baseline_has_build_error {
            if let Some(reason) = detect_build_or_syntax_error(output) {
                return Verdict::Unresolved(reason.to_string());
            }
        }

        Verdict::Fail
    }
}

/// Detect common syntax, import, or compile errors caused by splitting coupled hunks.
pub fn detect_build_or_syntax_error(output: &str) -> Option<&'static str> {
    const PATTERNS: &[(&str, &str)] = &[
        ("SyntaxError:", "python SyntaxError"),
        ("IndentationError:", "python IndentationError"),
        ("TabError:", "python TabError"),
        ("ImportError:", "python ImportError"),
        ("ModuleNotFoundError:", "python ModuleNotFoundError"),
        ("NameError:", "python NameError"),
        ("ERROR collecting ", "pytest collection error"),
        ("error[E", "rustc compile error"),
        ("could not compile `", "cargo build error"),
        ("SyntaxError: Unexpected token", "js/ts SyntaxError"),
        ("Cannot find module ", "node module resolution error"),
        ("error TS", "typescript compile error"),
        ("undefined reference to ", "linker error"),
        ("fatal error: ", "c/c++ fatal compile error"),
        ("cannot find symbol", "java compile error"),
        ("syntax error: unexpected", "go syntax error"),
        ("undefined: ", "go undefined symbol"),
    ];

    for (needle, label) in PATTERNS {
        if output.contains(needle) {
            return Some(label);
        }
    }
    None
}

pub fn run_test_command(cwd: &Path, slot_idx: usize, cfg: &RunConfig) -> ProbeResult {
    let start = Instant::now();

    let mut command = build_shell_command(&cfg.cmd);
    command
        .current_dir(cwd)
        .env("DIFFSECT_SLOT", slot_idx.to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    #[cfg(unix)]
    {
        command.process_group(0);
    }

    let mut child = match command.spawn() {
        Ok(c) => c,
        Err(e) => {
            return ProbeResult {
                verdict: Verdict::Unresolved(format!("failed to spawn command: {}", e)),
                exit_code: None,
                duration_ms: start.elapsed().as_millis() as u64,
                output_tail: e.to_string(),
            };
        }
    };

    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();

    let out_handle = thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut r) = stdout_pipe {
            let _ = r.read_to_end(&mut buf);
        }
        String::from_utf8_lossy(&buf).into_owned()
    });

    let err_handle = thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut r) = stderr_pipe {
            let _ = r.read_to_end(&mut buf);
        }
        String::from_utf8_lossy(&buf).into_owned()
    });

    let timeout = Duration::from_secs(cfg.timeout_secs.max(1));
    let mut timed_out = false;
    let mut exit_code: Option<i32> = None;

    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                exit_code = status.code();
                break;
            }
            Ok(None) => {
                if start.elapsed() >= timeout {
                    timed_out = true;
                    kill_child_tree(&mut child);
                    let _ = child.wait();
                    break;
                }
                thread::sleep(Duration::from_millis(15));
            }
            Err(_) => {
                kill_child_tree(&mut child);
                let _ = child.wait();
                break;
            }
        }
    }

    let stdout = out_handle.join().unwrap_or_default();
    let stderr = err_handle.join().unwrap_or_default();

    let combined = if stderr.is_empty() {
        stdout
    } else if stdout.is_empty() {
        stderr
    } else {
        format!("{}\n{}", stdout, stderr)
    };

    let verdict = cfg.classify(exit_code, timed_out, &combined);
    let output_tail = tail_lines(&combined, 35);

    ProbeResult {
        verdict,
        exit_code,
        duration_ms: start.elapsed().as_millis() as u64,
        output_tail,
    }
}

#[cfg(unix)]
fn build_shell_command(cmd: &str) -> Command {
    let mut c = Command::new("sh");
    c.arg("-c").arg(cmd);
    c
}

#[cfg(windows)]
fn build_shell_command(cmd: &str) -> Command {
    let mut c = Command::new("cmd");
    c.arg("/C").arg(cmd);
    c
}

fn kill_child_tree(child: &mut std::process::Child) {
    #[cfg(unix)]
    {
        let pid = child.id();
        // Send SIGKILL to the entire process group (-pid) created via process_group(0)
        let _ = Command::new("kill")
            .arg("-9")
            .arg(format!("-{}", pid))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    let _ = child.kill();
}

pub fn tail_lines(text: &str, max_lines: usize) -> String {
    let lines: Vec<&str> = text.lines().collect();
    if lines.len() <= max_lines {
        text.trim().to_string()
    } else {
        lines[lines.len() - max_lines..].join("\n").trim().to_string()
    }
}
