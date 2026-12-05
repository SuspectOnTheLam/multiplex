//! M4 tables (protocols.md §6.7), one module per table. Foundation wrote each
//! with its row struct and basic CRUD; afterwards the area that uses a table
//! owns its module (this file stays frozen):
//!
//! | module | owner |
//! |---|---|
//! | [`projects`] (+ `project_repos`) | lifecycle |
//! | [`artifact_publications`] | cloud |
//! | [`team_shares`] | team |
//!
//! Reads are free functions over [`crate::Queries`]; writes take a
//! [`crate::WriteTx`]. Only `projects` bumps the global revision (it is part
//! of `state`); the others are read by their own methods. The new columns
//! (`sessions.compacting`, `workspaces.{project_id, members,
//! stack_parent_id}`) are fields of `SessionPatch`/`NewSession` and
//! `WorkspacePatch`/`NewWorkspace`.

pub mod artifact_publications;
pub mod projects;
pub mod team_shares;
