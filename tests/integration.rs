use serde_json::Value;
use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};
use tempfile::TempDir;

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_diffsect")
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .output()
        .expect("git failed to spawn");
    assert!(
        out.status.success(),
        "git {:?} failed:\nstdout: {}\nstderr: {}",
        args,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn init_py_repo() -> TempDir {
    let dir = TempDir::new().unwrap();
    let p = dir.path();
    git(p, &["init", "-q"]);
    git(p, &["config", "user.email", "test@diffsect.dev"]);
    git(p, &["config", "user.name", "diffsect-test"]);

    fs::write(
        p.join("math_ops.py"),
        r#"def add(a, b):
    return a + b


def sub(a, b):
    return a - b


def mul(a, b):
    return a * b


def div_int(a, b):
    return a // b
"#,
    )
    .unwrap();

    fs::write(
        p.join("text_ops.py"),
        r#"def shout(s):
    return s.upper()


def whisper(s):
    return s.lower()


def trim(s):
    return s.strip()
"#,
    )
    .unwrap();

    fs::write(
        p.join("test_all.py"),
        r#"import unittest
import math_ops
import text_ops


class TestAll(unittest.TestCase):
    def test_add(self):
        self.assertEqual(math_ops.add(2, 3), 5)

    def test_sub(self):
        self.assertEqual(math_ops.sub(7, 2), 5)

    def test_mul(self):
        self.assertEqual(math_ops.mul(4, 5), 20)

    def test_div(self):
        self.assertEqual(math_ops.div_int(9, 2), 4)

    def test_text(self):
        self.assertEqual(text_ops.shout("hi"), "HI")
        self.assertEqual(text_ops.whisper("HI"), "hi")
        self.assertEqual(text_ops.trim(" ok "), "ok")


if __name__ == "__main__":
    unittest.main()
"#,
    )
    .unwrap();

    git(p, &["add", "."]);
    git(p, &["commit", "-q", "-m", "init"]);
    dir
}

#[test]
fn isolates_single_culprit_and_reverts_cleanly_without_leaking_worktrees() {
    let repo = init_py_repo();
    let p = repo.path();

    // Introduce 6 edits across 2 files; ONLY mul() has a bug!
    fs::write(
        p.join("math_ops.py"),
        r#"def add(a, b):
    # benign comment 1
    return a + b


def sub(a, b):
    # benign comment 2
    return a - b


def mul(a, b):
    return a * b + 1  # BUG


def div_int(a, b):
    # benign comment 3
    return a // b
"#,
    )
    .unwrap();

    fs::write(
        p.join("text_ops.py"),
        r#"def shout(s):
    # benign comment 4
    return s.upper()


def whisper(s):
    # benign comment 5
    return s.lower()


def trim(s):
    # benign comment 6
    return s.strip()
"#,
    )
    .unwrap();

    // 1. Run with --json --fine and verify exact 1-hunk isolation without mutating working tree
    let out = Command::new(bin())
        .args([
            "-C",
            p.to_str().unwrap(),
            "--fine",
            "--json",
            "-j",
            "4",
            "python3 -m unittest test_all.py -q",
        ])
        .output()
        .unwrap();

    assert!(
        out.status.success(),
        "diffsect failed:\nstderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let report: Value = serde_json::from_slice(&out.stdout).expect("valid json");
    assert_eq!(report["culprit_count"], 1);
    assert_eq!(report["clean_rest_verdict"]["status"], "pass");
    assert_eq!(report["culprits"][0]["file"], "math_ops.py");
    let lines = report["culprits"][0]["lines"].as_array().unwrap();
    assert!(
        lines.iter().any(|l| l.as_str().unwrap().contains("a * b + 1")),
        "expected culprit hunk to contain bug line, got {:?}",
        lines
    );

    // Ensure zero leaked git worktrees
    let wt_list = git(p, &["worktree", "list"]);
    assert_eq!(wt_list.lines().count(), 1, "leaked worktrees:\n{}", wt_list);

    // 2. Run --revert-culprit --fine and verify ONLY the bug was reverted while all 5 benign comments remain!
    let rev_out = Command::new(bin())
        .args([
            "-C",
            p.to_str().unwrap(),
            "--fine",
            "--revert-culprit",
            "--quiet",
            "python3 -m unittest test_all.py -q",
        ])
        .output()
        .unwrap();
    assert!(
        rev_out.status.success(),
        "--revert-culprit failed:\nstderr: {}",
        String::from_utf8_lossy(&rev_out.stderr)
    );

    let math_after = fs::read_to_string(p.join("math_ops.py")).unwrap();
    assert!(!math_after.contains("a * b + 1"), "bug should be reverted");
    assert!(math_after.contains("# benign comment 1"), "benign edit 1 must remain");
    assert!(math_after.contains("# benign comment 2"), "benign edit 2 must remain");
    assert!(math_after.contains("# benign comment 3"), "benign edit 3 must remain");

    let text_after = fs::read_to_string(p.join("text_ops.py")).unwrap();
    assert!(text_after.contains("# benign comment 4"));
    assert!(text_after.contains("# benign comment 6"));

    // Running unittest directly on the working tree must now PASS!
    let test_status = Command::new("python3")
        .current_dir(p)
        .args(["-m", "unittest", "test_all.py", "-q"])
        .status()
        .unwrap();
    assert!(test_status.success(), "working tree tests should pass after --revert-culprit");
}

#[test]
fn handles_coupled_two_hunk_bug_with_unresolved_nameerror() {
    let repo = init_py_repo();
    let p = repo.path();

    // Hunk 1 adds helper `bad_scale`, Hunk 2 (benign), Hunk 3 calls `bad_scale` inside mul().
    // Testing Hunk 3 without Hunk 1 triggers NameError -> UNRESOLVED!
    fs::write(
        p.join("math_ops.py"),
        r#"def bad_scale(x):
    return x + 10


def add(a, b):
    # harmless
    return a + b


def sub(a, b):
    # harmless
    return a - b


def mul(a, b):
    return bad_scale(a * b)


def div_int(a, b):
    # harmless
    return a // b
"#,
    )
    .unwrap();

    let out = Command::new(bin())
        .args([
            "-C",
            p.to_str().unwrap(),
            "--fine",
            "--json",
            "-j",
            "4",
            "python3 -m unittest test_all.py -q",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["culprit_count"], 2, "report: {}", report);
    assert!(report["unresolved_probes"].as_u64().unwrap() >= 1);
    assert_eq!(report["clean_rest_verdict"]["status"], "pass");
}

#[test]
fn bisects_actual_syntax_error_without_false_unresolved_filtering() {
    let repo = init_py_repo();
    let p = repo.path();

    fs::write(
        p.join("math_ops.py"),
        r#"def add(a, b):
    # ok
    return a + b


def sub(a, b):
    return a - b


def mul(a, b):
    return a * b + (  # intentional SyntaxError


def div_int(a, b):
    # ok
    return a // b
"#,
    )
    .unwrap();

    let out = Command::new(bin())
        .args([
            "-C",
            p.to_str().unwrap(),
            "--fine",
            "--json",
            "python3 -m unittest test_all.py -q",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "should bisect SyntaxError cleanly; stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["culprit_count"], 1);
    assert_eq!(report["clean_rest_verdict"]["status"], "pass");
}

#[test]
fn finds_multiple_independent_bugs_with_all_and_range_and_fail_match() {
    let repo = init_py_repo();
    let p = repo.path();

    // Commit a branch change with TWO independent bugs (one in math_ops.mul, one in text_ops.shout)
    fs::write(
        p.join("math_ops.py"),
        r#"def add(a, b):
    # benign
    return a + b


def sub(a, b):
    return a - b


def mul(a, b):
    return a * b + 99  # BUG 1


def div_int(a, b):
    return a // b
"#,
    )
    .unwrap();
    fs::write(
        p.join("text_ops.py"),
        r#"def shout(s):
    return s.lower()  # BUG 2


def whisper(s):
    return s.lower()


def trim(s):
    # benign
    return s.strip()
"#,
    )
    .unwrap();

    git(p, &["add", "."]);
    git(p, &["commit", "-q", "-m", "pr with two bugs"]);

    // 1. --range HEAD~1..HEAD --all finds BOTH independent culprits
    let out = Command::new(bin())
        .args([
            "-C",
            p.to_str().unwrap(),
            "--range",
            "HEAD~1..HEAD",
            "--fine",
            "--all",
            "--json",
            "python3 -m unittest test_all.py -q",
        ])
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["clean_rest_verdict"]["status"], "fail");
    assert_eq!(report["culprit_count"], 1);
    assert_eq!(report["additional_culprit_sets"].as_array().unwrap().len(), 1);

    // 2. --fail-match isolates ONLY the shout() bug even though mul() is also broken
    let out2 = Command::new(bin())
        .args([
            "-C",
            p.to_str().unwrap(),
            "--range",
            "HEAD~1..HEAD",
            "--fine",
            "--fail-match",
            "AssertionError: 'hi' != 'HI'",
            "--json",
            "python3 -m unittest test_all.py -q",
        ])
        .output()
        .unwrap();
    assert!(out2.status.success(), "stderr: {}", String::from_utf8_lossy(&out2.stderr));
    let report2: Value = serde_json::from_slice(&out2.stdout).unwrap();
    assert_eq!(report2["culprit_count"], 1);
    assert_eq!(report2["culprits"][0]["file"], "text_ops.py");
}

#[test]
fn mcp_stdio_server_handles_initialize_list_and_bisect() {
    let repo = init_py_repo();
    let p = repo.path();

    fs::write(
        p.join("math_ops.py"),
        r#"def add(a, b):
    # benign
    return a + b


def sub(a, b):
    return a - b


def mul(a, b):
    return a * b + 7  # BUG


def div_int(a, b):
    return a // b
"#,
    )
    .unwrap();

    let mut child = Command::new(bin())
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    {
        let stdin = child.stdin.as_mut().unwrap();
        writeln!(
            stdin,
            r#"{{"jsonrpc":"2.0","id":1,"method":"initialize","params":{{}}}}"#
        )
        .unwrap();
        writeln!(
            stdin,
            r#"{{"jsonrpc":"2.0","method":"notifications/initialized"}}"#
        )
        .unwrap();
        writeln!(
            stdin,
            r#"{{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{{}}}}"#
        )
        .unwrap();
        writeln!(
            stdin,
            r#"{{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{{"name":"inspect_diff","arguments":{{"repo":"{}","fine":true}}}}}}"#,
            p.to_str().unwrap()
        )
        .unwrap();
        writeln!(
            stdin,
            r#"{{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{{"name":"bisect_diff","arguments":{{"repo":"{}","test_cmd":"python3 -m unittest test_all.py -q","fine":true,"jobs":2}}}}}}"#,
            p.to_str().unwrap()
        )
        .unwrap();
    }

    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());

    let lines: Vec<Value> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines.len(), 4, "expected 4 JSON-RPC responses");
    assert_eq!(lines[0]["result"]["serverInfo"]["name"], "diffsect");
    assert_eq!(lines[1]["result"]["tools"].as_array().unwrap().len(), 2);
    assert_eq!(lines[2]["result"]["isError"], false);
    assert_eq!(lines[3]["result"]["isError"], false);

    let bisect_text = lines[3]["result"]["content"][0]["text"].as_str().unwrap();
    let bisect_json: Value = serde_json::from_str(bisect_text).unwrap();
    assert_eq!(bisect_json["culprit_count"], 1);
    assert_eq!(bisect_json["clean_rest_verdict"]["status"], "pass");
}
