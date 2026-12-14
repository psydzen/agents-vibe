//! agents-vibe — multi-account switcher for the OpenAI Codex CLI.
//!
//! Layering (see `docs/specs/2026-09-29-agents-vibe-design.md` §14): `cli` and `tui`
//! sit on the `switcher` façade and the `autoswitch` engine; those sit on the
//! `store` and `codex` layers; everything shares `model`, `paths`, `fsutil`,
//! `errors`, `printer`, and `jsonout`.

pub mod errors;
pub mod fsutil;
pub mod model;
pub mod paths;
mod profile_sync;
pub mod provider;
pub mod usage_math;

pub mod jsonout;
pub mod logging;
pub mod printer;

pub mod claude;
pub mod codex;
pub mod store;

pub mod autoswitch;
pub mod choice;
pub mod collect;
pub mod cswap_store;
pub mod rotate;
pub mod session;
mod session_history;
pub mod switcher;
pub mod transfer;

pub mod cli;
pub mod tui;
pub mod web;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
