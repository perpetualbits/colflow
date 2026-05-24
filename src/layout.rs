//! Newspaper-column distribution and row-by-row emission.
//!
//! This module takes the flat list of `VisualRow`s produced by wrapping and
//! arranges them into N columns using newspaper (top-to-bottom, then left-to-
//! right) flow. It then emits them row-by-row, padding short columns with
//! spaces so that subsequent columns stay aligned.
//!
//! All columns are the same width: `floor(available / N)`. Any remainder cells
//! (at most N−1) are left unused at the right edge of the terminal. This keeps
//! the wrap width identical to the allocated column width for every column,
//! avoiding the one-cell under-fill that results from wrapping to the narrowest
//! width while allocating a wider width to the leftmost columns.

use crate::wrap::VisualRow;
use std::io::Write;

/// Layout parameters computed from CLI arguments.
#[derive(Debug, Clone)]
pub struct LayoutConfig {
    /// Total number of columns to lay out.
    pub num_columns: usize,
    /// Display cell width allocated to each column, indexed 0..num_columns.
    /// All entries are equal (uniform column width).
    pub column_widths: Vec<usize>,
    /// The string printed in the gap between adjacent columns. Its display
    /// width is exactly `gap` cells (padded or truncated to fit).
    pub separator: String,
    /// Display cell width of the separator string.
    pub separator_cells: usize,
}

/// Compute the per-column widths for a given total display width, column count,
/// and gap size.
///
/// `total_width` — available terminal cells across all columns and gaps.
/// `num_columns` — how many columns to create (must be ≥ 1).
/// `gap`         — cells between adjacent columns.
///
/// Returns a Vec of identical column widths: `floor(available / num_columns)`.
/// At most N−1 cells go unused at the right edge of the terminal. All columns
/// are the same width so the wrap width matches the allocation width exactly,
/// eliminating the one-cell under-fill that arises when different columns have
/// different widths but all content is wrapped to the narrowest one.
pub fn compute_column_widths(total_width: usize, num_columns: usize, gap: usize) -> Vec<usize> {
    // Sanity: need at least one column.
    let num_columns = num_columns.max(1);

    // Total cells consumed by gaps between columns (there are n-1 gaps).
    let total_gap_cells = gap.saturating_mul(num_columns.saturating_sub(1));

    // Cells available for content after subtracting all gaps.
    let available = total_width.saturating_sub(total_gap_cells);

    // Uniform width: floor division. Any remainder cells go unused at the right
    // edge rather than being distributed unevenly across columns, which would
    // require wrapping content at different widths per column.
    let col_width = (available / num_columns).max(1);

    vec![col_width; num_columns]
}

/// Compute the auto column count using the formula from the spec.
///
/// `total_width`   — terminal width in cells.
/// `min_col_width` — minimum column width the user is willing to accept.
/// `gap`           — cells between adjacent columns.
///
/// Returns at least 1.
pub fn auto_column_count(total_width: usize, min_col_width: usize, gap: usize) -> usize {
    // Formula: floor((width + gap) / (min_col_width + gap)), clamped to ≥ 1.
    let denom = min_col_width.saturating_add(gap);
    if denom == 0 {
        return 1;
    }
    let n = (total_width.saturating_add(gap)) / denom;
    n.max(1)
}

/// Build the separator string.
///
/// `separator_input` — the raw string from the CLI (may be shorter or longer
///                     than `gap` cells).
/// `gap`             — the target cell width for the separator.
///
/// Returns the separator padded or truncated to exactly `gap` display cells,
/// and the number of cells it occupies (always == gap unless gap == 0).
pub fn build_separator(separator_input: &str, gap: usize) -> (String, usize) {
    use crate::ansi::display_width;

    // Measure the raw separator width.
    let raw_width = display_width(separator_input);

    if raw_width == gap {
        // Exact match — use as-is.
        return (separator_input.to_owned(), gap);
    }

    if raw_width > gap {
        // Separator is wider than the gap: truncate by chars until we fit.
        let mut result = String::new();
        let mut cells: usize = 0;
        for ch in separator_input.chars() {
            let w = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
            if cells + w > gap {
                break;
            }
            result.push(ch);
            cells += w;
        }
        // Pad with spaces to reach exactly `gap` cells.
        while cells < gap {
            result.push(' ');
            cells += 1;
        }
        (result, gap)
    } else {
        // Separator is narrower: pad with trailing spaces.
        let mut result = separator_input.to_owned();
        let mut cells = raw_width;
        while cells < gap {
            result.push(' ');
            cells += 1;
        }
        (result, gap)
    }
}

/// Distribute `rows` into `num_columns` columns using newspaper flow, then
/// write the result to `out`.
///
/// Newspaper flow: the rows are divided into N chunks of size
/// `ceil(total_rows / N)`. Column 0 gets the first chunk, column 1 the next,
/// etc. The last column may be shorter.
///
/// `rows`   — all visual rows from all logical lines, in order.
/// `config` — layout parameters (column count, widths, separator).
/// `out`    — destination writer (typically a BufWriter around stdout).
///
/// Returns `Ok(())` on success, or propagates any I/O error.
pub fn emit<W: Write>(
    rows: &[VisualRow],
    config: &LayoutConfig,
    out: &mut W,
) -> anyhow::Result<()> {
    let total_rows = rows.len();
    let num_columns = config.num_columns;

    // Degenerate case: nothing to emit.
    if total_rows == 0 || num_columns == 0 {
        writeln!(out)?;
        return Ok(());
    }

    // Rows per column: ceil(total_rows / num_columns).
    let rows_per_column = total_rows.div_ceil(num_columns);

    // The number of output rows equals `rows_per_column` (the first column's
    // height). Later columns may run out of rows early and get padding.
    let output_row_count = rows_per_column;

    for output_row_index in 0..output_row_count {
        // Build one output line by joining the corresponding row from each column.
        let mut line = String::new();

        for column_index in 0..num_columns {
            // Compute the index into `rows` for (column_index, output_row_index).
            let row_index = column_index * rows_per_column + output_row_index;

            // Width allocated to this column.
            let col_width = config.column_widths.get(column_index).copied().unwrap_or(1);

            if row_index < total_rows {
                // There is a real row for this column slot.
                let visual_row = &rows[row_index];
                line.push_str(&visual_row.content);

                // Pad the row to exactly `col_width` display cells.
                let padding_needed = col_width.saturating_sub(visual_row.display_cells);
                for _ in 0..padding_needed {
                    line.push(' ');
                }
            } else {
                // This column has run out of rows — emit a blank slot of the
                // correct width so subsequent columns stay aligned.
                for _ in 0..col_width {
                    line.push(' ');
                }
            }

            // Append the separator after every column except the last.
            if column_index < num_columns - 1 {
                line.push_str(&config.separator);
            }
        }

        // Trim trailing whitespace to keep output clean (the last column's
        // padding only matters if there are columns to its right).
        let trimmed = line.trim_end_matches(' ');
        writeln!(out, "{}", trimmed)?;
    }

    Ok(())
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wrap::VisualRow;

    // Helper to make a VisualRow with display_cells == content.len() (ASCII only).
    fn row(s: &str) -> VisualRow {
        VisualRow {
            content: s.to_owned(),
            display_cells: s.len(), // safe for ASCII-only test strings
        }
    }

    #[test]
    fn test_compute_column_widths_uniform() {
        // 200 cells, 4 columns, 2-cell gap → available = 194, 194/4 = 48 (r 2 discarded).
        // All 4 columns get 48 cells; 2 remainder cells go unused at the right edge.
        let widths = compute_column_widths(200, 4, 2);
        assert_eq!(widths.len(), 4);
        assert!(
            widths.iter().all(|&w| w == 48),
            "all widths should be 48, got {:?}",
            widths
        );
        // Total used ≤ total_width.
        let total_used: usize = widths.iter().sum::<usize>() + 2 * 3;
        assert!(total_used <= 200);
    }

    #[test]
    fn test_compute_column_widths_single() {
        let widths = compute_column_widths(80, 1, 2);
        assert_eq!(widths, vec![80]);
    }

    #[test]
    fn test_auto_column_count_basic() {
        // width=200, min_col=40, gap=2 → (200+2)/(40+2) = 202/42 = 4.
        assert_eq!(auto_column_count(200, 40, 2), 4);
    }

    #[test]
    fn test_auto_column_count_minimum_one() {
        // Even with a very wide min_col, must return at least 1.
        assert_eq!(auto_column_count(50, 100, 2), 1);
    }

    #[test]
    fn test_distribute_even() {
        // 6 rows into 3 columns → 2 rows each.
        let rows: Vec<VisualRow> = (0..6).map(|i| row(&format!("row{}", i))).collect();
        let config = LayoutConfig {
            num_columns: 3,
            column_widths: vec![10, 10, 10],
            separator: "  ".to_owned(),
            separator_cells: 2,
        };
        let mut buf: Vec<u8> = Vec::new();
        emit(&rows, &config, &mut buf).unwrap();
        let output = String::from_utf8(buf).unwrap();
        let lines: Vec<&str> = output.lines().collect();
        // Should produce 2 output lines (ceil(6/3) = 2).
        assert_eq!(lines.len(), 2);
    }

    #[test]
    fn test_distribute_uneven_last_column_short() {
        // 7 rows into 3 columns → rows_per_col = ceil(7/3) = 3.
        // Col 0: rows 0,1,2; Col 1: rows 3,4,5; Col 2: row 6 (then padding).
        let rows: Vec<VisualRow> = (0..7).map(|i| row(&i.to_string())).collect();
        let config = LayoutConfig {
            num_columns: 3,
            column_widths: vec![5, 5, 5],
            separator: "  ".to_owned(),
            separator_cells: 2,
        };
        let mut buf: Vec<u8> = Vec::new();
        emit(&rows, &config, &mut buf).unwrap();
        let output = String::from_utf8(buf).unwrap();
        let lines: Vec<&str> = output.lines().collect();
        // ceil(7/3) = 3 output rows.
        assert_eq!(lines.len(), 3);
    }

    #[test]
    fn test_build_separator_exact() {
        let (sep, cells) = build_separator("  ", 2);
        assert_eq!(sep, "  ");
        assert_eq!(cells, 2);
    }

    #[test]
    fn test_build_separator_padded() {
        // " │ " is 3 display cells. If gap=4, should pad to 4 cells.
        // Note: `sep.len()` is byte length, not cell count. │ is 3 UTF-8 bytes,
        // so the padded result has 1+3+1+1 = 6 bytes but still 4 display cells.
        let (sep, cells) = build_separator(" │ ", 4);
        assert_eq!(cells, 4);
        // Verify cell count directly instead of byte length.
        assert_eq!(crate::ansi::display_width(&sep), 4);
    }

    #[test]
    fn test_build_separator_truncated() {
        // A 5-cell separator truncated to gap=2.
        let (sep, cells) = build_separator("abcde", 2);
        assert_eq!(cells, 2);
        assert_eq!(sep, "ab");
    }
}
