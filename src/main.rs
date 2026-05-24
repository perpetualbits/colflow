//! colflow — CLI entry point, I/O glue, and top-level orchestration.
//!
//! Reads all of stdin into memory, wraps each logical line into visual rows,
//! then lays the rows out in newspaper-column format and writes them to stdout.
//!
//! The pipeline:
//!   stdin  →  read_lines  →  wrap_line (per line)  →  emit (layout)  →  stdout

use anyhow::Context;
use clap::Parser;
use colflow::{
    layout::{auto_column_count, build_separator, compute_column_widths, emit, LayoutConfig},
    wrap::{wrap_line, WrapConfig},
};
use std::io::{self, BufWriter, Read, Write};

// ---------------------------------------------------------------------------
// CLI definition
// ---------------------------------------------------------------------------

/// Reflow line-oriented text from stdin into multiple visual columns.
///
/// Designed for use on very wide terminals (e.g. 32:9 ultrawide monitors)
/// where vertical scrolling wastes most of the horizontal space.
///
/// Examples:
///   make 2>&1 | colflow -n 3 | less -R
///   find / -type f 2>/dev/null | colflow
///   dmesg | colflow -n 4
#[derive(Parser, Debug)]
#[command(author, version, about, long_about = None)]
struct Cli {
    /// Number of columns. If omitted, auto-computed from terminal width and
    /// --min-col-width.
    #[arg(short = 'n', long = "columns")]
    columns: Option<usize>,

    /// Total output width in cells. Default: detect from stdout's terminal
    /// size; fall back to 200.
    #[arg(short = 'w', long = "width")]
    width: Option<usize>,

    /// Minimum column width used when auto-choosing the column count.
    #[arg(short = 'm', long = "min-col-width", default_value_t = 40)]
    min_col_width: usize,

    /// Cells of horizontal gap between columns.
    #[arg(short = 'g', long = "gap", default_value_t = 2)]
    gap: usize,

    /// String drawn in the gap between columns. Padded or truncated to --gap
    /// cells. Default is two spaces. A useful alternative is " │ ".
    #[arg(short = 's', long = "separator", default_value = "  ")]
    separator: String,

    /// Strip ANSI SGR sequences from input entirely instead of carrying them
    /// across wrap boundaries.
    #[arg(long = "no-color")]
    no_color: bool,

    /// Truncate lines longer than the column width with "…" instead of
    /// wrapping them onto additional rows.
    #[arg(long = "truncate")]
    truncate: bool,
}

// ---------------------------------------------------------------------------
// Terminal width detection
// ---------------------------------------------------------------------------

/// Detect the terminal width of stdout in display cells.
///
/// Returns `Some(width)` if the terminal size can be determined, or `None`
/// otherwise. The caller falls back to 200 cells.
///
/// Detection order:
///   1. `$COLUMNS` environment variable (set by many shells and respected by
///      tools like `less`).
///   2. `tput cols` subprocess (portable, no extra dependencies).
fn detect_terminal_width() -> Option<usize> {
    // Check $COLUMNS first — cheapest and most portable.
    if let Ok(cols) = std::env::var("COLUMNS") {
        if let Ok(n) = cols.trim().parse::<usize>() {
            if n > 0 {
                return Some(n);
            }
        }
    }

    // Fall back to `tput cols`, which queries the terminal via ioctl internally.
    // This works on Linux, macOS, and BSDs without pulling in extra crates.
    let output = std::process::Command::new("tput")
        .arg("cols")
        .output()
        .ok()?;

    if output.status.success() {
        let s = String::from_utf8(output.stdout).ok()?;
        let n = s.trim().parse::<usize>().ok()?;
        if n > 0 {
            return Some(n);
        }
    }

    None
}

// ---------------------------------------------------------------------------
// Main
// ---------------------------------------------------------------------------

fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();

    // --- Step 1: Read all of stdin ---
    let mut raw_input = String::new();
    io::stdin()
        .read_to_string(&mut raw_input)
        .context("failed to read stdin")?;

    // --- Step 2: Determine display width ---
    let total_width = cli
        .width
        .unwrap_or_else(|| detect_terminal_width().unwrap_or(200));

    // --- Step 3: Determine column count ---
    let num_columns = cli
        .columns
        .unwrap_or_else(|| auto_column_count(total_width, cli.min_col_width, cli.gap));
    // Clamp to at least 1.
    let num_columns = num_columns.max(1);

    // --- Step 4: Compute per-column widths ---
    let column_widths = compute_column_widths(total_width, num_columns, cli.gap);

    // All columns have the same width, so any entry gives the wrap width.
    let wrap_col_width = column_widths[0];

    // --- Step 5: Build the separator ---
    let (separator, separator_cells) = build_separator(&cli.separator, cli.gap);

    // --- Step 6: Build wrap config ---
    let wrap_config = WrapConfig {
        column_width: wrap_col_width,
        truncate: cli.truncate,
        no_color: cli.no_color,
    };

    // --- Step 7: Wrap every logical line into visual rows ---
    let mut all_rows = Vec::new();
    for line in raw_input.lines() {
        let rows = wrap_line(line, &wrap_config);
        all_rows.extend(rows);
    }

    // --- Step 8: Emit the layout ---
    let layout_config = LayoutConfig {
        num_columns,
        column_widths,
        separator,
        separator_cells,
    };

    // Wrap stdout in a BufWriter for performance — we may be writing many
    // short lines and we want to minimise syscall overhead.
    let stdout = io::stdout();
    let mut writer = BufWriter::new(stdout.lock());

    emit(&all_rows, &layout_config, &mut writer).context("failed to write to stdout")?;

    // Ensure all buffered output is flushed before exit.
    writer.flush().context("failed to flush stdout")?;

    Ok(())
}
