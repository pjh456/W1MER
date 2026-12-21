//! W1MER domain library.
//!
//! The binary in `main.rs` is a thin argument parser over these modules:
//! schema/state/roadmap/frontmatter are the domain model, `cmd` holds the
//! command implementations, and `git`/`util` are the I/O primitives.
//! Keeping them in a library makes the rules unit-testable without spawning
//! the CLI and leaves room for embedders (MCP server, editor plugin, ...).

pub mod assets;
pub mod cmd;
pub mod frontmatter;
pub mod git;
pub mod roadmap;
pub mod schema;
pub mod state;
pub mod tasks;
pub mod util;
pub mod wstore;
