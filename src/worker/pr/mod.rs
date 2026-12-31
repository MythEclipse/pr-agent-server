//! PR pipeline cluster — ported from `legacy/worker/src/pr/*.ts` (~7k lines).
//!
//! One `.rs` per TS file, plus this `mod.rs`. Public surface (other clusters and
//! the CLI depend on these exact names/signatures):
//!   - `crate::worker::pr::pipeline::run_tick(deps: &WorkerDeps) -> Vec<String>`
//!   - `crate::worker::pr::pipeline::process_pr(deps, &OpenPr) -> PrResult`
//!   - `crate::worker::pr::pipeline::{PrResult, Ctx, WorkerDeps}` (re-exported)
//!   - `crate::worker::pr::scan::{OpenPr, gather_open_prs}`
//!
//! No file outside `src/worker/pr/` is touched.

pub mod autofix;
pub mod bump_guard;
pub mod ci;
pub mod ci_evidence;
pub mod close;
pub mod commit_status;
pub mod context;
pub mod fix_loop;
pub mod gates;
pub mod lockfix;
pub mod managers;
pub mod merge;
pub mod pins;
pub mod pipeline;
pub mod rebase;
pub mod relock;
pub mod review;
pub mod safety;
pub mod scan;
pub mod steps;
pub mod workflows;

pub use context::{Ctx, PrResult};
pub use pipeline::{process_pr, run_tick};
pub use scan::{OpenPr, gather_open_prs};
