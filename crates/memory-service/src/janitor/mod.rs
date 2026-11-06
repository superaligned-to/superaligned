//! The janitor: its ledger, its proposal files, its clock and its operator
//! surface (ported from `apps/server/src/janitor-*.ts`).
//!
//! The ledger records what each run changed, the proposal file records every
//! envelope one run proposed so an operator can apply or restore a single
//! action days later, and the schedule module is the in-process clock that
//! fires one run per local calendar day. `janitor_cron` (the expression
//! validity and the slot/next computation) stays a top-level
//! module because the settings schema already depended on it.

pub mod admin;
pub mod ledger;
pub mod proposals;
pub mod schedule;

pub mod entity_jobs;
pub mod handlers;
pub mod memory_jobs;
pub mod queue;
pub mod sweeper;
