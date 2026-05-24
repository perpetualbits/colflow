# colless — Implementation Prompt for Claude Code

Please implement a Rust CLI tool called `colless`. It is an interactive
pager — think `less`, but it displays its buffer as N newspaper-flow
columns across a wide terminal, and scrolling reflows the columns rather
than scrolling each column independently.

Typical use:

    colless build.log
    journalctl -b | colless
    colless -n 4 huge-trace.txt

## Relationship to `colflow`

This is the interactive sibling of `colflow`, a one-shot filter that does
the same column layout in batch. If a `colflow` crate exists in the same
workspace or on the local filesystem, reuse its `ansi` and `wrap` modules
(display-width measurement, ANSI escape scanning, SGR-state-aware line
wrapping) by depending on it as a path dependency. If not, implement those
pieces here following the same approach described in this prompt.

The crucial difference: `colflow` reads stdin to EOF, lays it out once,
writes stdout, exits. `colless` reads its input into memory (or mmaps a
file), enters raw-mode full-screen UI, and re-renders on every scroll event.

## Scope

  * Read input from a file argument, or from stdin if no file is given
    (the standard pager pattern: `cmd | colless`).
  * Display the buffer as N newspaper-flow columns filling the terminal.
  * Support scrolling, paging, jump-to-top/bottom, and incremental search.
  * On terminal resize, reflow and repaint correctly.
  * Quit cleanly, restoring the terminal and not littering scrollback.

Out of scope: editing, following a growing file (`tail -f` style), multiple
buffers, syntax highlighting beyond what's already in the input as ANSI.

## CLI surface (clap with derive)

    colless [OPTIONS] [FILE]

      FILE                       Path to read. If omitted, read stdin.
                                 If stdin is a TTY and no FILE given, error
                                 out with a useful message (same as less).

      -n, --columns <N>          Number of columns. Default: auto from
                                 terminal width and --min-col-width.
      -m, --min-col-width <COLS> Minimum column width when auto-choosing -n.
                                 Default: 40.
      -g, --gap <COLS>           Gap between columns, in cells. Default: 2.
      -s, --separator <STR>      String drawn in the gap. Default: "  ".
                                 Pad/truncate to match --gap.
          --no-color             Strip ANSI SGR from input.
      -h, --help
      -V, --version

## Newspaper-flow semantics with a scroll offset

The buffer is a sequence of *logical lines*. Each logical line, given a
column width, expands to one or more *visual rows*. Pre-compute the visual
rows for every logical line once at startup and after every resize, and
cache them in a flat `Vec<VisualRow>`. Total visual row count `V` and
terminal height `H` (minus 1 for the status line) determine the display.

At any moment the pager has a *scroll offset* `top_visual_row` into that
flat vector. The screen shows:

    column 1: visual rows [top_visual_row + 0*H .. top_visual_row + 1*H)
    column 2: visual rows [top_visual_row + 1*H .. top_visual_row + 2*H)
    column 3: visual rows [top_visual_row + 2*H .. top_visual_row + 3*H)
    ...

So if the user scrolls down by one row, `top_visual_row += 1` and the
entire picture shifts: the top line of column 1 disappears, everything
moves up by one within its column, and one new line enters at the bottom
of the rightmost column. The top of column 2 is now what was the second
line of column 1. This is the flowed-scrolling behavior the user wants.

Clamp `top_visual_row` so we never scroll past the end: maximum value is
`max(0, V - N * H)` where N is the column count. Past the end, columns
that have no rows are padded with spaces.

## Keybindings (less-compatible where reasonable)

Movement:
  j, Down, Enter          scroll down 1 visual row
  k, Up                   scroll up 1 visual row
  Space, PageDown, Ctrl-F scroll down by one screenful (N * H rows)
  b, PageUp, Ctrl-B       scroll up by one screenful
  d, Ctrl-D               scroll down by half a screenful
  u, Ctrl-U               scroll up by half a screenful
  g, Home                 jump to top (top_visual_row = 0)
  G, End                  jump to bottom (top_visual_row = max)

Width controls (these are colless-specific, less doesn't have them):
  +                       increase column count by 1, reflow
  -                       decrease column count by 1 (min 1), reflow

Search:
  /                       prompt for pattern, search forward
  ?                       prompt for pattern, search backward
  n                       next match in current direction
  N                       previous match
  Esc                     cancel search prompt

Other:
  q, Ctrl-C               quit
  r, Ctrl-L               force redraw

A "match" means: any visual row whose underlying *logical* line contains
the pattern. When the user jumps to a match, set `top_visual_row` so the
match's visual row is in the first column, roughly one-third of the way
down (same heuristic less uses). Highlight matches with reverse video,
overlaid on top of whatever SGR state the row already carries — restore
the carried SGR state after the highlight.

For v1, search patterns are plain substrings, case-sensitive. A future
version can add regex and case-insensitivity.

## Status line

Bottom row of the terminal, drawn in reverse video. Format:

    [filename or "(stdin)"]  rows top–bottom/total  cols=N  H=H  [search: pattern]

The "top–bottom" is the range of visual rows currently shown across all
columns. Right-align a percentage at the far right: `(top / V) * 100`.

## Architecture

    colless/
      Cargo.toml
      README.md
      src/
        main.rs       — CLI, file/stdin loading, top-level loop
        buffer.rs     — Buffer: logical lines + visual-row cache
        ansi.rs       — (reuse from colflow if available; else implement)
        wrap.rs       — (reuse from colflow if available; else implement)
        layout.rs     — given buffer + offset + geometry, produce frame
        render.rs     — paint a frame to stdout using crossterm
        input.rs      — translate key events into Action enum
        search.rs     — find next/prev match, manage current pattern
        ui.rs         — status line, search prompt, message popups

Top-level loop in `main.rs`:

    1. Load input into Buffer.
    2. Enter raw mode, alternate screen, hide cursor.
    3. Install panic hook + Drop guard to restore terminal on any exit.
    4. Compute initial geometry; build VisualRow cache.
    5. Loop:
         a. Render current frame.
         b. Block on next event (key or resize).
         c. Update state (top_visual_row, column count, search state).
         d. If resize, rebuild VisualRow cache.
       Until Action::Quit.
    6. Drop guard restores terminal.

## Key implementation details

### Terminal handling

Use `crossterm` for: raw mode, alternate screen, key events, resize
events, cursor positioning, SGR output, mouse wheel (optional). It's
cross-platform, well-maintained, and the standard choice.

  * Enter alternate screen on startup (`EnterAlternateScreen`) and leave it
    on exit. This is what makes `less` and `vim` not pollute scrollback.
  * Enable raw mode so we get keys without line-buffering.
  * Hide the cursor while displaying content; show it during search prompt.
  * Install a panic hook that restores the terminal before the panic
    message is printed. Otherwise a crash leaves the user's terminal in
    raw mode with no cursor.
  * Use a Drop guard struct that does the same on normal exit. The guard
    pattern is the only reliable way to ensure cleanup runs.

### Visual-row cache

The Buffer stores logical lines as `Vec<String>` (one byte slice per line,
newline-stripped). Separately it stores a `Vec<VisualRow>` where each
`VisualRow` is:

    struct VisualRow {
        logical_line_index: usize,  // which logical line this came from
        byte_start: usize,          // byte offset within that logical line
        byte_end: usize,            // exclusive
        sgr_prefix: String,         // SGR state to re-establish at start
    }

Building this cache is O(total bytes) and only needs to happen at startup
and on resize / column-width change. With 100k logical lines averaging
2 visual rows each, that's 200k entries — trivial in memory and fast to
slice into.

For very large inputs (>100MB) consider lazy wrapping (only wrap lines
visible plus a window around them), but don't bother in v1 unless tests
show a problem. `less` handles huge files by mmapping and lazy-wrapping;
matching that is a v2 concern.

### Resize handling

On `Event::Resize(cols, rows)`:

  1. Recompute column count if it was auto-selected, else keep user choice.
  2. Recompute column width.
  3. Rebuild VisualRow cache.
  4. Try to preserve the user's scroll position by *logical line*: before
     rebuilding, note the logical line index at `top_visual_row`. After
     rebuilding, find the first visual row whose `logical_line_index`
     equals that, and set `top_visual_row` to it.
  5. Clamp and repaint.

Without step 4 the user gets thrown to a random spot on every resize.

### SGR state across columns

A visual row's `sgr_prefix` is the SGR state active at its start, taken
from the wrap logic. When rendering, emit the prefix, then the row's
bytes, then `\x1b[0m` before drawing the separator. This is exactly the
same carry logic colflow uses, and the same caveats apply: track at
minimum fg/bg/bold/dim/italic/underline/reverse/strike, or simply remember
the concatenation of uncancelled SGR sequences and re-emit that prefix.

### Search

Maintain:

    enum SearchState { None, Active { pattern: String, direction: Dir } }

When the user presses `/`, draw a prompt on the status line, read keys
into a `String` until Enter (accept) or Esc (cancel). On Enter, find the
first logical line at-or-after the current top whose text (with ANSI
stripped) contains the pattern. Set `top_visual_row` to one-third down.

`n` and `N` re-run the search from the appropriate position.

For highlight: during rendering, after a row's bytes are written, scan
the row's visible *displayed* text for the pattern and overprint each
match with `\x1b[7m...\x1b[27m` (reverse on/off). Be careful with the
position math — you're overprinting at cell positions, not byte
positions, and SGR escapes in the row don't move the cursor.

For v1 it's acceptable to do simpler: re-render the row with matches
wrapped in reverse-video escapes, computed by walking the row's text
and the pattern in parallel. Document whichever approach you pick.

## Comment density and style

Same rules as colflow: **at least 50% of non-blank lines are comments.**
Every function gets a comment block explaining purpose, inputs, outputs,
and invariants. Every non-trivial line gets a comment. Self-explaining
variable names — `top_visual_row` not `t`, `logical_line_index` not `i`.
Module-level `//!` doc comments at the top of every file.

No `unwrap()` outside main and tests. No `unsafe`. Use `anyhow` for
error handling at boundaries.

## Tests

Unit tests:

  * `buffer::build_visual_rows`: known input produces expected row count,
    correct logical_line_index mapping, correct sgr_prefix on rows where
    color spans a wrap.
  * `layout::frame_for`: given a synthetic buffer and offset, the
    returned frame's column contents match expectation.
  * `search::find_next`: correctly skips past current match, wraps from
    end to start (or doesn't, depending on your decision — document it).

Integration tests are hard for a TUI. Write at minimum a "smoke test"
that starts the binary with a tiny file via `expectrl` or similar, sends
`q`, and verifies clean exit with code 0 and a terminal-restored stdout.
Mark these `#[ignore]` if the CI environment can't allocate a pty.

## README

  * One-paragraph pitch: "less, but newspaper-flowed across the width
    of your ultrawide terminal."
  * Install: `cargo install --path .`
  * Keybinding reference table.
  * Examples: paging a build log, journalctl, a long find output.
  * Design notes section: why a separate tool from colflow, how visual
    rows and the scroll offset work, why the alternate screen matters.
  * Known limitations: no follow mode, no regex search yet, large files
    load fully into memory, full-screen TUI input (vim, htop) is not
    a supported input shape (it's a pager, feed it line-oriented text).

## Acceptance

Before declaring done:

    cargo build --release
    cargo test
    cargo clippy -- -D warnings
    cargo fmt --check

Then a manual smoke run: `journalctl -b | colless -n 3`, scroll with j/k,
page with Space/b, jump with g/G, resize the terminal window and confirm
reflow preserves position, search for a word with `/`, quit with `q`,
verify the terminal is fully restored (cursor visible, normal screen,
no leftover artifacts in scrollback).
