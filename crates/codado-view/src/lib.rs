//! Pure transcript rendering: session state → styled, wrapped, cached lines, drawn virtualized
//! into a ratatui `Buffer`. No terminal or network I/O, so it is unit-testable and benchable.
//! PUBLIC API CONTRACT — codado-tui and codado-bench compile against these signatures.

mod fmt;
mod highlight;
pub mod markdown;
mod par;
mod partial_json;
mod parts;
pub mod theme;
mod tools;
pub mod transcript;
mod wrap;

pub use highlight::preload as preload_highlighting;
pub use theme::{ColorDepth, Theme};
pub use wrap::display_safe;
pub use transcript::{Hit, Transcript, TranscriptOptions, TranscriptStats};
