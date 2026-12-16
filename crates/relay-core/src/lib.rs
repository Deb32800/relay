//! Relay core: everything that does not touch the OS or the network.
//!
//! - [`plan`]: the line-based command language the model writes, including
//!   `expect` lines that let the client check progress without asking the model.
//! - [`snapshot`]: a compact, flattened view of the UI (UI Automation on Windows).
//! - [`expect`]: checks expectations against snapshots in microseconds.
//! - [`safety`]: decides which actions need the user's approval.
//! - [`skill`]: record a finished task once, replay it without the model.

pub mod expect;
pub mod plan;
pub mod safety;
pub mod skill;
pub mod snapshot;

pub use expect::{check, Expectation, Outcome};
pub use plan::{parse_line, Action, Line, ParseError, Target};
pub use snapshot::{Element, Rect, Snapshot};
