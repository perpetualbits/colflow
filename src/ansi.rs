//! ANSI escape-sequence scanner, SGR state tracking, and display-width measurement.
//!
//! This module is the foundation for everything else. It answers two questions:
//!   1. How many terminal cells does this string occupy?
//!   2. Where do escape sequences begin and end?
//!
//! We implement a small, self-contained scanner rather than pulling in a full
//! terminal emulator. The scanner recognises exactly the sequences documented
//! in the colflow spec and passes everything else through unmolested.

use unicode_width::UnicodeWidthChar;

// ---------------------------------------------------------------------------
// Escape-sequence classification
// ---------------------------------------------------------------------------

/// The kind of ANSI escape sequence found at a position in a byte slice.
///
/// `byte_len` is the total number of bytes the sequence occupies (including
/// the leading ESC byte). `is_sgr` is true only for CSI sequences whose final
/// byte is `m` (Select Graphic Rendition — colors, bold, etc.).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EscapeSpan {
    /// Number of bytes this escape sequence occupies (including leading ESC).
    pub byte_len: usize,
    /// True iff this is a CSI … m sequence (SGR — colors/style).
    pub is_sgr: bool,
    /// The raw bytes of the sequence, for re-emission.
    pub raw: Vec<u8>,
}

/// Try to parse one escape sequence starting at `bytes[pos]`.
///
/// `bytes` — the full input buffer.
/// `pos`   — index of the leading ESC byte (0x1B); caller must verify this.
///
/// Returns `Some(EscapeSpan)` if a complete, recognisable sequence is found,
/// or `None` if the byte at `pos` is not ESC or the sequence is incomplete /
/// unrecognised (treat as a literal ESC in that case).
pub fn parse_escape(bytes: &[u8], pos: usize) -> Option<EscapeSpan> {
    // Must start with ESC.
    if bytes.get(pos) != Some(&0x1B) {
        return None;
    }

    let after_esc = pos + 1;

    match bytes.get(after_esc) {
        // CSI sequence: ESC [ ... <final byte in 0x40..=0x7E>
        Some(&b'[') => {
            let param_start = after_esc + 1; // byte after '['
            let mut scan = param_start;

            // Parameter/intermediate bytes: 0x20–0x3F
            while scan < bytes.len() && bytes[scan] >= 0x20 && bytes[scan] <= 0x3F {
                scan += 1;
            }

            // Final byte: 0x40–0x7E (@..~)
            if scan < bytes.len() && bytes[scan] >= 0x40 && bytes[scan] <= 0x7E {
                let final_byte = bytes[scan];
                let total_len = scan - pos + 1;
                let raw = bytes[pos..=scan].to_vec();
                return Some(EscapeSpan {
                    byte_len: total_len,
                    // SGR ends with 'm' (0x6D)
                    is_sgr: final_byte == b'm',
                    raw,
                });
            }

            // Incomplete or malformed CSI — treat as literal ESC.
            None
        }

        // OSC sequence: ESC ] ... BEL   or   ESC ] ... ESC \
        Some(&b']') => {
            let mut scan = after_esc + 1; // byte after ']'

            loop {
                if scan >= bytes.len() {
                    // Incomplete — leave for literal handling.
                    return None;
                }
                // BEL terminates the OSC.
                if bytes[scan] == 0x07 {
                    let total_len = scan - pos + 1;
                    let raw = bytes[pos..=scan].to_vec();
                    return Some(EscapeSpan {
                        byte_len: total_len,
                        is_sgr: false,
                        raw,
                    });
                }
                // ST = ESC \ also terminates the OSC.
                if bytes[scan] == 0x1B && bytes.get(scan + 1) == Some(&b'\\') {
                    let end = scan + 1; // the '\' byte
                    let total_len = end - pos + 1;
                    let raw = bytes[pos..=end].to_vec();
                    return Some(EscapeSpan {
                        byte_len: total_len,
                        is_sgr: false,
                        raw,
                    });
                }
                scan += 1;
            }
        }

        // Other ESC + single-byte sequences (ESC =, ESC >, ESC M, …).
        // Consume the two bytes and contribute zero width.
        Some(&second) if (0x20..=0x7E).contains(&second) => {
            let raw = vec![0x1B, second];
            Some(EscapeSpan {
                byte_len: 2,
                is_sgr: false,
                raw,
            })
        }

        // ESC at end of input or followed by a control byte — treat as literal.
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// SGR state — accumulated color/style prefix
// ---------------------------------------------------------------------------

/// Tracks the SGR (color/style) state within a logical line.
///
/// Rather than modelling individual attributes (foreground, bold, …), we
/// remember the raw sequence of SGR bytes accumulated since the last reset.
/// On a wrap boundary we emit a reset at the end of the visual row and
/// re-emit the accumulated prefix at the start of the next one.
///
/// This approach is slightly over-broad (it may re-emit sequences that were
/// later overridden within the line) but is always safe: the terminal will
/// arrive at the correct final state after processing the prefix. It is much
/// simpler than modelling each attribute individually and handles the 256-color
/// and true-color cases without special-casing.
#[derive(Debug, Clone, Default)]
pub struct SgrState {
    /// Raw bytes of all SGR sequences seen since the last ESC[0m reset.
    /// Empty means "default rendition" — no prefix needed.
    accumulated: Vec<u8>,
}

impl SgrState {
    /// Create a new, empty (default-rendition) SGR state.
    pub fn new() -> Self {
        Self::default()
    }

    /// Update state after encountering `span`, which must be an SGR sequence.
    ///
    /// `span` — an EscapeSpan with `is_sgr == true` whose raw bytes form a
    ///           complete CSI … m sequence.
    pub fn apply(&mut self, span: &EscapeSpan) {
        debug_assert!(span.is_sgr);

        // ESC[0m (reset) — clear the accumulated prefix; we are back to default.
        // We check for the common compact forms: ESC[m and ESC[0m.
        if span.raw == b"\x1b[m" || span.raw == b"\x1b[0m" {
            self.accumulated.clear();
        } else {
            // Any other SGR: append to the accumulated state so the full
            // sequence can be re-emitted after a wrap.
            self.accumulated.extend_from_slice(&span.raw);
        }
    }

    /// Returns `true` if the current state is the default rendition (no SGR
    /// prefix needed at the start of a new row).
    pub fn is_default(&self) -> bool {
        self.accumulated.is_empty()
    }

    /// Return the bytes that must be prepended to a new visual row to restore
    /// the current SGR state. Returns an empty slice if no prefix is needed.
    pub fn prefix_bytes(&self) -> &[u8] {
        &self.accumulated
    }
}

// ---------------------------------------------------------------------------
// Display-width measurement
// ---------------------------------------------------------------------------

/// A segment of a string: either a run of printable Unicode text, or an
/// escape sequence.
#[derive(Debug, Clone)]
pub enum Segment<'a> {
    /// Printable text (after tab expansion and control-char replacement).
    /// `display_cells` is the number of terminal cells it occupies.
    Text {
        /// The original byte slice (may include multi-byte UTF-8 sequences).
        bytes: &'a [u8],
        /// Display cell count of this text segment.
        display_cells: usize,
    },
    /// An ANSI escape sequence.
    Escape(EscapeSpan),
}

/// Expand tab characters in `line` to spaces, using 8-cell tab stops.
///
/// `line` — a single logical line (no newline character).
///
/// Returns the tab-expanded version as an owned String.
pub fn expand_tabs(line: &str) -> String {
    let mut output = String::with_capacity(line.len());
    // Track current visual column to compute tab-stop distance.
    let mut current_col: usize = 0;

    for ch in line.chars() {
        if ch == '\t' {
            // Advance to the next multiple-of-8 column (minimum 1 space).
            let spaces_needed = 8 - (current_col % 8);
            for _ in 0..spaces_needed {
                output.push(' ');
            }
            current_col += spaces_needed;
        } else {
            // For non-tab characters, still need to account for their width
            // when tracking the column position (ANSI sequences are 0-width).
            let ch_width = UnicodeWidthChar::width(ch).unwrap_or(0);
            output.push(ch);
            current_col += ch_width;
        }
    }

    output
}

/// Replace control characters (except ESC, which is handled by the escape
/// scanner) with the visible placeholder "·" (U+00B7 MIDDLE DOT, 1 cell).
///
/// `s` — a string that has already had tabs expanded.
///
/// Returns an owned String with control chars replaced.
pub fn replace_control_chars(s: &str) -> String {
    let mut output = String::with_capacity(s.len());
    for ch in s.chars() {
        // ESC is handled by the ANSI scanner; pass it through here.
        if ch == '\x1B' {
            output.push(ch);
        } else if ch.is_control() {
            // U+00B7 MIDDLE DOT as a visible stand-in for any control char.
            output.push('·');
        } else {
            output.push(ch);
        }
    }
    output
}

/// Compute the display cell width of a string, accounting for ANSI escapes,
/// Unicode wide characters, and combining marks.
///
/// `s` — a string that may contain ANSI escape sequences. Tabs should have
///       been expanded before calling this (expand_tabs).
///
/// Returns the total number of terminal cells the visible text occupies.
pub fn display_width(s: &str) -> usize {
    let bytes = s.as_bytes();
    let mut total_cells: usize = 0;
    let mut pos: usize = 0;

    while pos < bytes.len() {
        if bytes[pos] == 0x1B {
            // Try to consume an escape sequence without adding width.
            if let Some(span) = parse_escape(bytes, pos) {
                pos += span.byte_len;
                continue;
            }
        }

        // Decode one UTF-8 character manually to avoid re-scanning as bytes.
        // We use the str slice trick: find the next char boundary.
        let remaining = &s[byte_offset_to_char_boundary(s, pos)..];
        if let Some(ch) = remaining.chars().next() {
            let ch_width = UnicodeWidthChar::width(ch).unwrap_or(0);
            total_cells += ch_width;
            pos += ch.len_utf8();
        } else {
            // Malformed UTF-8 — skip one byte.
            pos += 1;
        }
    }

    total_cells
}

/// Find the nearest valid UTF-8 char boundary at or after `byte_pos` in `s`.
///
/// `s`        — the original string.
/// `byte_pos` — a byte index, which may or may not be a char boundary.
///
/// Returns a byte index that is guaranteed to be a valid char boundary.
fn byte_offset_to_char_boundary(s: &str, byte_pos: usize) -> usize {
    let mut pos = byte_pos;
    // Advance until we hit a char boundary (or the end of the string).
    while pos < s.len() && !s.is_char_boundary(pos) {
        pos += 1;
    }
    pos
}

/// Parse a string into a sequence of `Segment`s, separating escape sequences
/// from printable text runs.
///
/// `s` — input string, already tab-expanded and control-char replaced.
///
/// Returns a `Vec<Segment>` in source order. Each Segment::Text carries
/// its precomputed display cell count so callers don't need to re-measure.
pub fn segment(s: &str) -> Vec<Segment<'_>> {
    let bytes = s.as_bytes();
    let mut segments: Vec<Segment<'_>> = Vec::new();
    let mut pos: usize = 0;
    // Start of the current text run (byte index into `s`).
    let mut text_run_start: usize = 0;
    // Cell count accumulated for the current text run.
    let mut text_run_cells: usize = 0;

    while pos < bytes.len() {
        if bytes[pos] == 0x1B {
            if let Some(span) = parse_escape(bytes, pos) {
                // Flush the current text run before this escape.
                if pos > text_run_start {
                    segments.push(Segment::Text {
                        bytes: &bytes[text_run_start..pos],
                        display_cells: text_run_cells,
                    });
                    text_run_cells = 0;
                }
                text_run_start = pos + span.byte_len;
                pos += span.byte_len;
                segments.push(Segment::Escape(span));
                continue;
            }
        }

        // Measure the next character and add it to the current text run.
        let char_boundary = byte_offset_to_char_boundary(s, pos);
        let remaining = &s[char_boundary..];
        if let Some(ch) = remaining.chars().next() {
            let ch_width = UnicodeWidthChar::width(ch).unwrap_or(0);
            text_run_cells += ch_width;
            pos += ch.len_utf8();
        } else {
            pos += 1; // skip malformed byte
        }
    }

    // Flush any trailing text run.
    if text_run_start < bytes.len() {
        segments.push(Segment::Text {
            bytes: &bytes[text_run_start..],
            display_cells: text_run_cells,
        });
    }

    segments
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    // --- display_width ---

    #[test]
    fn test_width_ascii() {
        assert_eq!(display_width("hello"), 5);
    }

    #[test]
    fn test_width_cjk() {
        // Each CJK ideograph is 2 cells.
        assert_eq!(display_width("你好"), 4);
    }

    #[test]
    fn test_width_combining_marks() {
        // 'e' (1 cell) + combining acute accent U+0301 (0 cells) = 1 cell.
        assert_eq!(display_width("e\u{0301}"), 1);
    }

    #[test]
    fn test_width_sgr_zero() {
        // SGR sequences contribute 0 cells.
        assert_eq!(display_width("\x1b[31mhello\x1b[0m"), 5);
    }

    #[test]
    fn test_width_osc8_hyperlink() {
        // OSC 8 hyperlink: ESC ] 8 ; ; url BEL   link text   ESC ] 8 ; ; BEL
        let hyperlink = "\x1b]8;;https://example.com\x07click here\x1b]8;;\x07";
        assert_eq!(display_width(hyperlink), 10); // "click here"
    }

    #[test]
    fn test_width_mixed() {
        // Bold red CJK + reset — 2 cells for the ideograph, 0 for escapes.
        assert_eq!(display_width("\x1b[1;31m你\x1b[0m"), 2);
    }

    #[test]
    fn test_width_empty() {
        assert_eq!(display_width(""), 0);
    }

    // --- expand_tabs ---

    #[test]
    fn test_tab_expansion_start_of_line() {
        // Tab at start → 8 spaces.
        assert_eq!(expand_tabs("\thello"), "        hello");
    }

    #[test]
    fn test_tab_expansion_mid_line() {
        // "ab" takes 2 cells; next tab stop is 8, so 6 spaces.
        assert_eq!(expand_tabs("ab\thello"), "ab      hello");
    }

    // --- parse_escape ---

    #[test]
    fn test_parse_csi_sgr() {
        let seq = b"\x1b[1;31m";
        let span = parse_escape(seq, 0).unwrap();
        assert_eq!(span.byte_len, seq.len());
        assert!(span.is_sgr);
    }

    #[test]
    fn test_parse_csi_non_sgr() {
        // ESC[2J  — erase display (final byte 'J', not 'm')
        let seq = b"\x1b[2J";
        let span = parse_escape(seq, 0).unwrap();
        assert!(!span.is_sgr);
        assert_eq!(span.byte_len, 4);
    }

    #[test]
    fn test_parse_osc_bel() {
        let seq = b"\x1b]8;;https://x.com\x07";
        let span = parse_escape(seq, 0).unwrap();
        assert!(!span.is_sgr);
        assert_eq!(span.byte_len, seq.len());
    }

    #[test]
    fn test_parse_osc_st() {
        let seq = b"\x1b]8;;https://x.com\x1b\\";
        let span = parse_escape(seq, 0).unwrap();
        assert_eq!(span.byte_len, seq.len());
    }

    #[test]
    fn test_parse_two_byte_esc() {
        let seq = b"\x1b=rest";
        let span = parse_escape(seq, 0).unwrap();
        assert_eq!(span.byte_len, 2);
        assert!(!span.is_sgr);
    }

    // --- SgrState ---

    #[test]
    fn test_sgr_state_reset_clears() {
        let mut state = SgrState::new();
        let bold = EscapeSpan {
            byte_len: 4,
            is_sgr: true,
            raw: b"\x1b[1m".to_vec(),
        };
        let reset = EscapeSpan {
            byte_len: 4,
            is_sgr: true,
            raw: b"\x1b[0m".to_vec(),
        };
        state.apply(&bold);
        assert!(!state.is_default());
        state.apply(&reset);
        assert!(state.is_default());
    }

    #[test]
    fn test_sgr_state_accumulates() {
        let mut state = SgrState::new();
        let red = EscapeSpan {
            byte_len: 7,
            is_sgr: true,
            raw: b"\x1b[31m".to_vec(),
        };
        let bold = EscapeSpan {
            byte_len: 4,
            is_sgr: true,
            raw: b"\x1b[1m".to_vec(),
        };
        state.apply(&red);
        state.apply(&bold);
        // Both sequences should be in the prefix.
        let prefix = state.prefix_bytes();
        assert!(prefix.windows(5).any(|w| w == b"\x1b[31m"));
        assert!(prefix.windows(4).any(|w| w == b"\x1b[1m"));
    }
}
