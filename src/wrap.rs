//! Wrapping a single logical line into one or more visual rows.
//!
//! A "logical line" is a single line from stdin (after newline stripping).
//! A "visual row" is a string of at most `column_width` display cells, suitable
//! for placement in one slot of a column layout.
//!
//! This module handles:
//!   - Cell-accurate wrapping (never splitting inside a multi-byte char or
//!     inside an ANSI escape, never splitting between a base char and its
//!     combining marks).
//!   - Truncation mode: cut at column_width - 1 cells and append "…".
//!   - SGR state carry: inject a reset at the end of each wrapped row and
//!     re-emit the accumulated SGR prefix at the start of the next row.
//!   - `--no-color` stripping: remove all SGR sequences from the line first.

use crate::ansi::{expand_tabs, parse_escape, replace_control_chars, segment, SgrState};

// The ELLIPSIS character used in truncation mode. It is exactly 1 display cell.
const ELLIPSIS: &str = "…";

/// Configuration passed to `wrap_line`.
#[derive(Debug, Clone)]
pub struct WrapConfig {
    /// Maximum number of display cells per visual row.
    pub column_width: usize,
    /// If true, truncate at `column_width - 1` cells and append "…" instead
    /// of wrapping to a new row.
    pub truncate: bool,
    /// If true, strip all SGR sequences from the line before wrapping.
    pub no_color: bool,
}

/// A single visual row produced by `wrap_line`.
///
/// Contains the bytes to be written verbatim to the output stream, plus the
/// display cell count so the layout stage knows how much padding to add.
#[derive(Debug, Clone)]
pub struct VisualRow {
    /// The content to emit (may contain ANSI escapes if no_color is false).
    pub content: String,
    /// Display cell count of the visible text in this row (excluding escapes).
    pub display_cells: usize,
}

/// Wrap (or truncate) one logical line into one or more `VisualRow`s.
///
/// `line`   — one line from stdin, not yet tab-expanded, still containing
///            raw ANSI escape sequences.
/// `config` — wrapping parameters (column width, truncate/wrap, no-color).
///
/// Returns a `Vec<VisualRow>`. The vec always has at least one entry (an empty
/// line produces a single row with zero cells).
///
/// SGR state is reset at the end of each visual row and restored at the start
/// of the next, so color does not leak across column boundaries.
pub fn wrap_line(line: &str, config: &WrapConfig) -> Vec<VisualRow> {
    // Step 1: Expand tabs so the rest of the pipeline works in cell counts.
    let tab_expanded = expand_tabs(line);

    // Step 2: Replace non-tab, non-ESC control characters with visible markers.
    let printable = replace_control_chars(&tab_expanded);

    // Step 3: Optionally strip SGR sequences entirely.
    let working: String = if config.no_color {
        strip_sgr(&printable)
    } else {
        printable
    };

    // An empty logical line produces exactly one empty visual row.
    if working.is_empty() {
        return vec![VisualRow {
            content: String::new(),
            display_cells: 0,
        }];
    }

    if config.truncate {
        truncate_line(&working, config.column_width)
    } else {
        wrap_line_inner(&working, config.column_width, config.no_color)
    }
}

/// Strip all SGR escape sequences from `s`, leaving other escapes in place.
///
/// `s` — input string which may contain ANSI escapes.
///
/// Returns a new String with SGR sequences removed.
fn strip_sgr(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut output = String::with_capacity(s.len());
    let mut pos: usize = 0;

    while pos < bytes.len() {
        if bytes[pos] == 0x1B {
            if let Some(span) = parse_escape(bytes, pos) {
                if !span.is_sgr {
                    // Non-SGR escapes (OSC hyperlinks, etc.) are kept.
                    output.push_str(std::str::from_utf8(&span.raw).unwrap_or(""));
                }
                // SGR escapes are silently dropped.
                pos += span.byte_len;
                continue;
            }
        }
        // Regular byte — find the char boundary and copy the whole char.
        let remaining = &s[char_boundary_at(s, pos)..];
        if let Some(ch) = remaining.chars().next() {
            output.push(ch);
            pos += ch.len_utf8();
        } else {
            pos += 1;
        }
    }

    output
}

/// Truncate `line` to at most `column_width` cells, appending "…" if truncated.
///
/// `line`         — pre-processed input (tabs expanded, controls replaced).
/// `column_width` — maximum cells for the output row.
///
/// Returns a single-element Vec containing the (possibly truncated) visual row.
fn truncate_line(line: &str, column_width: usize) -> Vec<VisualRow> {
    // Budget: the ellipsis costs 1 cell, so effective budget is column_width - 1.

    let segs = segment(line);
    let mut output = String::new();
    let mut cells_used: usize = 0;
    let mut sgr_state = SgrState::new();
    let mut truncated = false;

    'outer: for seg in &segs {
        match seg {
            crate::ansi::Segment::Escape(span) => {
                // Escape sequences consume 0 cells — always include them,
                // and update SGR state if relevant.
                if span.is_sgr {
                    sgr_state.apply(span);
                }
                output.push_str(std::str::from_utf8(&span.raw).unwrap_or(""));
            }
            crate::ansi::Segment::Text {
                bytes,
                display_cells,
            } => {
                if cells_used + display_cells <= column_width {
                    // Whole segment fits — take it.
                    output.push_str(std::str::from_utf8(bytes).unwrap_or(""));
                    cells_used += display_cells;
                } else {
                    // Partial segment — take chars until budget is exhausted.
                    let text = std::str::from_utf8(bytes).unwrap_or("");
                    for ch in text.chars() {
                        let ch_width = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
                        if cells_used + ch_width + 1 > column_width {
                            // +1 for the ellipsis; no room for this char.
                            truncated = true;
                            break 'outer;
                        }
                        output.push(ch);
                        cells_used += ch_width;
                    }
                }
            }
        }
    }

    if truncated {
        // Reset any active SGR before appending the ellipsis.
        if !sgr_state.is_default() {
            output.push_str("\x1b[0m");
        }
        output.push_str(ELLIPSIS);
        cells_used += 1; // ellipsis is 1 cell
    }

    vec![VisualRow {
        content: output,
        display_cells: cells_used,
    }]
}

/// Wrap `line` into multiple visual rows of at most `column_width` cells.
///
/// `line`         — pre-processed input (tabs expanded, controls replaced,
///                  SGR possibly stripped if no_color was set before this call).
/// `column_width` — maximum cells per visual row.
/// `no_color`     — if true, skip SGR carry (SGR already stripped).
///
/// Returns a Vec of VisualRows. SGR state is reset at the end of each row and
/// re-established at the start of the next.
fn wrap_line_inner(line: &str, column_width: usize, no_color: bool) -> Vec<VisualRow> {
    let segs = segment(line);
    let mut rows: Vec<VisualRow> = Vec::new();

    // Current visual row being assembled.
    let mut current_row = String::new();
    // Display cells used in the current visual row so far.
    let mut cells_in_row: usize = 0;
    // SGR state as we scan through the logical line.
    let mut sgr_state = SgrState::new();

    for seg in &segs {
        match seg {
            crate::ansi::Segment::Escape(span) => {
                // Escape sequences are zero-width; emit them into the current row.
                if span.is_sgr && !no_color {
                    sgr_state.apply(span);
                }
                current_row.push_str(std::str::from_utf8(&span.raw).unwrap_or(""));
            }
            crate::ansi::Segment::Text { bytes, .. } => {
                // Walk char-by-char so we can handle wide chars straddling the boundary.
                let text = std::str::from_utf8(bytes).unwrap_or("");
                for ch in text.chars() {
                    let ch_width = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);

                    // A wide char (2 cells) that would overhang by 1 cell needs
                    // to be placed on the next row, not split.
                    if ch_width > 0 && cells_in_row + ch_width > column_width {
                        // Finish the current row: reset SGR and flush it.
                        finish_row(
                            &mut rows,
                            &mut current_row,
                            cells_in_row,
                            &sgr_state,
                            no_color,
                        );
                        cells_in_row = 0;
                        current_row = String::new();

                        // Re-establish SGR state at the start of the new row.
                        if !no_color && !sgr_state.is_default() {
                            current_row.push_str(
                                std::str::from_utf8(sgr_state.prefix_bytes()).unwrap_or(""),
                            );
                        }
                    }

                    current_row.push(ch);
                    // Combining marks (width 0) don't advance the cell counter.
                    cells_in_row += ch_width;

                    // If we've exactly hit the column width, flush now (next char
                    // will start a new row).
                    if cells_in_row == column_width && column_width > 0 {
                        finish_row(
                            &mut rows,
                            &mut current_row,
                            cells_in_row,
                            &sgr_state,
                            no_color,
                        );
                        cells_in_row = 0;
                        current_row = String::new();

                        if !no_color && !sgr_state.is_default() {
                            current_row.push_str(
                                std::str::from_utf8(sgr_state.prefix_bytes()).unwrap_or(""),
                            );
                        }
                    }
                }
            }
        }
    }

    // Flush any remaining content as the last row.
    if !current_row.is_empty() || rows.is_empty() {
        // Reset SGR at end of last row if needed.
        if !no_color && !sgr_state.is_default() {
            current_row.push_str("\x1b[0m");
        }
        rows.push(VisualRow {
            content: current_row,
            display_cells: cells_in_row,
        });
    }

    rows
}

/// Finish one visual row: append a SGR reset if needed, then push to `rows`.
///
/// `rows`       — accumulator to push the completed row into.
/// `row_buf`    — the string buffer for the current row (consumed).
/// `cells`      — display cell count for the row.
/// `sgr_state`  — current SGR state (so we know whether a reset is needed).
/// `no_color`   — if true, skip SGR reset.
fn finish_row(
    rows: &mut Vec<VisualRow>,
    row_buf: &mut String,
    cells: usize,
    sgr_state: &SgrState,
    no_color: bool,
) {
    // Append a reset escape at the end if there is active SGR state, so that
    // the terminal does not bleed color into the separator or the next column.
    if !no_color && !sgr_state.is_default() {
        row_buf.push_str("\x1b[0m");
    }
    rows.push(VisualRow {
        content: row_buf.clone(),
        display_cells: cells,
    });
}

/// Find the nearest valid UTF-8 char boundary at or after `byte_pos` in `s`.
fn char_boundary_at(s: &str, byte_pos: usize) -> usize {
    let mut pos = byte_pos;
    while pos < s.len() && !s.is_char_boundary(pos) {
        pos += 1;
    }
    pos
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(column_width: usize) -> WrapConfig {
        WrapConfig {
            column_width,
            truncate: false,
            no_color: false,
        }
    }

    fn cfg_trunc(column_width: usize) -> WrapConfig {
        WrapConfig {
            column_width,
            truncate: true,
            no_color: false,
        }
    }

    fn cfg_nocolor(column_width: usize) -> WrapConfig {
        WrapConfig {
            column_width,
            truncate: false,
            no_color: true,
        }
    }

    #[test]
    fn test_wrap_empty_line() {
        let rows = wrap_line("", &cfg(40));
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].display_cells, 0);
        assert_eq!(rows[0].content, "");
    }

    #[test]
    fn test_wrap_exactly_fits() {
        // A line of exactly 5 chars into a width-5 column → 1 row.
        let rows = wrap_line("hello", &cfg(5));
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].display_cells, 5);
    }

    #[test]
    fn test_wrap_one_over() {
        // 6 chars into width-5 → 2 rows: "hello" and "!".
        let rows = wrap_line("hello!", &cfg(5));
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].display_cells, 5);
        assert_eq!(rows[1].display_cells, 1);
    }

    #[test]
    fn test_wrap_cjk_straddling() {
        // Width=3, "ab" (2 cells) followed by "你" (2 cells).
        // "ab" fits in row 1; "你" doesn't fit with remaining 1 cell → row 2.
        let rows = wrap_line("ab你", &cfg(3));
        // Row 1: "ab" (2 cells), Row 2: "你" (2 cells)
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].display_cells, 2);
        assert_eq!(rows[1].display_cells, 2);
    }

    #[test]
    fn test_wrap_sgr_across_wrap() {
        // Bold text that wraps. The second row must start with the bold prefix
        // and the first row must end with a reset.
        let rows = wrap_line("\x1b[1mhello world\x1b[0m", &cfg(5));
        // "hello" → row 1, " worl" → row 2, "d" (with reset) → row 3
        assert!(rows.len() >= 2);
        // First row must end with reset (because SGR state was active).
        assert!(rows[0].content.ends_with("\x1b[0m"));
        // Second row must begin with the bold prefix.
        assert!(rows[1].content.starts_with("\x1b[1m"));
    }

    #[test]
    fn test_truncate_long_line() {
        let rows = wrap_line("hello world", &cfg_trunc(8));
        assert_eq!(rows.len(), 1);
        // Should end with ellipsis and be ≤ 8 cells.
        assert!(rows[0].content.ends_with('…'));
        assert!(rows[0].display_cells <= 8);
    }

    #[test]
    fn test_truncate_short_line() {
        // A short line should not be truncated.
        let rows = wrap_line("hi", &cfg_trunc(8));
        assert_eq!(rows.len(), 1);
        assert!(!rows[0].content.ends_with('…'));
    }

    #[test]
    fn test_no_color_strips_sgr() {
        let rows = wrap_line("\x1b[31mred text\x1b[0m", &cfg_nocolor(40));
        assert_eq!(rows.len(), 1);
        // No SGR sequences should appear in the output.
        assert!(!rows[0].content.contains("\x1b[31m"));
        assert!(!rows[0].content.contains("\x1b[0m"));
        assert_eq!(rows[0].content, "red text");
    }
}
