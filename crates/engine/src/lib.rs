//! Mnemora-Quipu engine — graph second brain (knowledge + code + bridge) for the
//! pi-agent harness. Heavy constraint: never touches Engram or gentle-shell;
//!owns its own SQLite database file (D3).
//!
//! This crate is the F1a core store (task T1 [S14,S1]): SQLite data layer with
//! WAL + one-writer discipline, versioned migrations under a startup lock
//! file, and the curated schema v0 (9 tables). Contracts: `docs/plan.md` §2
//! (D18) / §4; task registry `odd/tasks/plan-v1.md` T1; DSN discipline mirrors
//! `docs/research/MNEMORA_QUIPU_ENGRAM_REVERSE_ENGINEERING.md` §2.2.
//!
//! F1b (task T2 [S1,S4]) adds the canonical scope resolver — [`scope`], D10:
//! config → git → fail-closed, worktrees sharing one identity — plus migration
//! 002 and the Engram binding helpers in
//! [`store::scope_bindings`] (D15).

pub mod scope;
pub mod store;

pub use store::{Store, StoreError};
