//! colflow library — re-exports the internal modules so they are reachable
//! from integration tests and other crates without going through `main`.
//!
//! The actual logic lives in:
//!   - `ansi`   — escape scanning, SGR state, display-width measurement
//!   - `wrap`   — wrapping one logical line into visual rows
//!   - `layout` — newspaper distribution and row-by-row emission

pub mod ansi;
pub mod layout;
pub mod wrap;
