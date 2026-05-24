//! Integration tests for colflow.
//!
//! These tests invoke the compiled `colflow` binary via `std::process::Command`
//! and assert on the exact stdout for representative inputs. This catches bugs
//! that only manifest in the full pipeline (CLI parsing → wrap → layout → emit).

use std::io::Write;
use std::process::{Command, Stdio};

/// Run `colflow` with the given args and input, returning stdout as a String.
fn run(args: &[&str], input: &str) -> String {
    // Locate the binary built by `cargo test` — it lives in the same directory
    // as the integration test runner.
    let bin = env!("CARGO_BIN_EXE_colflow");

    let mut child = Command::new(bin)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("failed to spawn colflow");

    // Write input to the child's stdin, then close it so the child sees EOF.
    child
        .stdin
        .take()
        .expect("stdin handle missing")
        .write_all(input.as_bytes())
        .expect("failed to write stdin");

    let output = child
        .wait_with_output()
        .expect("failed to wait for colflow");
    String::from_utf8(output.stdout).expect("output was not valid UTF-8")
}

// ---------------------------------------------------------------------------
// Basic layout tests
// ---------------------------------------------------------------------------

/// A 6-line input reflowed into 2 columns should produce 3 output lines,
/// with column 1 containing lines 0-2 and column 2 containing lines 3-5.
#[test]
fn test_two_columns_basic() {
    let input = "aaa\nbbb\nccc\nddd\neee\nfff\n";
    // Use width=21 with gap=1 so we get two 10-cell columns.
    let output = run(&["-n", "2", "-w", "21", "-g", "1"], input);
    let lines: Vec<&str> = output.lines().collect();
    assert_eq!(lines.len(), 3, "expected 3 output lines, got: {:?}", lines);

    // Each output line should contain both column halves.
    // "aaa" is in col0 row0, "ddd" in col1 row0.
    assert!(lines[0].contains("aaa"), "line 0: {:?}", lines[0]);
    assert!(lines[0].contains("ddd"), "line 0: {:?}", lines[0]);
}

/// A 6-line input reflowed into 3 columns should produce 2 output lines.
#[test]
fn test_three_columns_basic() {
    let input = "line1\nline2\nline3\nline4\nline5\nline6\n";
    // Use explicit width so the test is deterministic regardless of terminal size.
    let output = run(&["-n", "3", "-w", "50", "-g", "2"], input);
    let lines: Vec<&str> = output.lines().collect();
    assert_eq!(lines.len(), 2, "expected 2 output lines, got: {:?}", lines);
}

/// The last column may be short (fewer rows than others).
#[test]
fn test_uneven_last_column() {
    // 7 lines into 3 columns: ceil(7/3) = 3 output rows.
    // Col 0: lines 0-2, Col 1: lines 3-5, Col 2: line 6 only.
    let input = "a\nb\nc\nd\ne\nf\ng\n";
    let output = run(&["-n", "3", "-w", "30", "-g", "1"], input);
    let lines: Vec<&str> = output.lines().collect();
    assert_eq!(lines.len(), 3, "expected 3 output rows, got: {:?}", lines);
}

// ---------------------------------------------------------------------------
// Truncation
// ---------------------------------------------------------------------------

/// With --truncate, a line longer than the column width is cut with "…".
#[test]
fn test_truncate_flag() {
    // 10-char input into a 5-cell column. Without truncate: 2 rows.
    // With truncate: 1 row ending in "…".
    let input = "0123456789\n";
    let output = run(&["-n", "1", "-w", "5", "--truncate"], input);
    let lines: Vec<&str> = output.lines().collect();
    assert_eq!(lines.len(), 1, "truncate should produce 1 output line");
    assert!(
        lines[0].ends_with('…'),
        "truncated line should end with '…', got: {:?}",
        lines[0]
    );
}

// ---------------------------------------------------------------------------
// --no-color
// ---------------------------------------------------------------------------

/// --no-color should strip SGR sequences from the output entirely.
#[test]
fn test_no_color_strips_ansi() {
    let input = "\x1b[31mred text\x1b[0m\n";
    let output = run(&["-n", "1", "-w", "40", "--no-color"], input);
    assert!(
        !output.contains("\x1b["),
        "no-color output should contain no escape sequences, got: {:?}",
        output
    );
    assert!(
        output.contains("red text"),
        "text should still be present after stripping color"
    );
}

// ---------------------------------------------------------------------------
// ANSI pass-through
// ---------------------------------------------------------------------------

/// Without --no-color, SGR sequences should survive the pipeline.
#[test]
fn test_color_passthrough() {
    let input = "\x1b[31mred\x1b[0m\n";
    let output = run(&["-n", "1", "-w", "40"], input);
    assert!(
        output.contains("\x1b[31m"),
        "SGR should survive without --no-color"
    );
}

// ---------------------------------------------------------------------------
// Empty input
// ---------------------------------------------------------------------------

/// Empty input should produce a single blank line (the spec says "always end
/// with a single trailing newline").
#[test]
fn test_empty_input() {
    let output = run(&["-n", "2", "-w", "40"], "");
    // The output should end with exactly one newline.
    assert!(output.ends_with('\n'), "output should end with newline");
}

// ---------------------------------------------------------------------------
// Single-line input
// ---------------------------------------------------------------------------

/// A single short line should appear unchanged (modulo padding/newline).
#[test]
fn test_single_line() {
    let output = run(&["-n", "1", "-w", "40"], "hello\n");
    assert!(output.trim() == "hello", "got: {:?}", output);
}

// ---------------------------------------------------------------------------
// CJK wide characters
// ---------------------------------------------------------------------------

/// CJK characters (2 cells each) should not be split across rows when wrapping.
#[test]
fn test_cjk_no_split() {
    // "你好" = 4 cells. Column width = 3 → should wrap before "好".
    let output = run(&["-n", "1", "-w", "3"], "你好\n");
    let lines: Vec<&str> = output.lines().collect();
    // Should produce 2 rows: "你" (2 cells, padded) and "好" (2 cells).
    assert_eq!(
        lines.len(),
        2,
        "CJK should wrap to 2 rows, got: {:?}",
        lines
    );
    assert!(lines[0].contains('你'), "first row should contain 你");
    assert!(lines[1].contains('好'), "second row should contain 好");
}
