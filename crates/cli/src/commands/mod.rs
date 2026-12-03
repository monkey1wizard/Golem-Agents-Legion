//! `gal` CLI subcommand handlers, split from main.rs by cohesion.
//! `run` (main.rs) dispatches to these `pub(crate)` handlers.

pub(crate) mod boundary_check;
pub(crate) mod cargo_test_commands;
pub(crate) mod converge_check;
pub(crate) mod dispatch;
pub(crate) mod doctor;
pub(crate) mod documentation_verification;
pub(crate) mod executor_smoke;
pub(crate) mod finalize_check;
pub(crate) mod finalize_hygiene;
pub(crate) mod finalize_scope;
pub(crate) mod format_repair;
mod implementation_recovery;
pub(crate) mod integration_branch;
pub(crate) mod invoke;
pub(crate) mod lifecycle;
pub(crate) mod markdown_fence;
pub(crate) mod marketplace_snapshot;
pub(crate) mod pipeline_clean;
pub(crate) mod pipeline_driver;
pub(crate) mod pipeline_execution;
pub(crate) mod pipeline_handback_check;
pub(crate) mod pipeline_host_hook;
pub(crate) mod pipeline_preflight;
pub(crate) mod planning_check;
pub(crate) mod prompt_check;
pub(crate) mod quickfix_check;
pub(crate) mod quickfix_hook;
pub(crate) mod quickfix_run;
pub(crate) mod refining_check;
pub(crate) mod refresh;
pub(crate) mod release;
pub(crate) mod release_notes;
pub(crate) mod report_capture;
pub(crate) mod restore;
pub(crate) mod state_merge;
pub(crate) mod system;
pub(crate) mod test_engine;
pub(crate) mod test_engine_build;
pub(crate) mod test_engine_precheck;
pub(crate) mod test_engine_selection;
pub(crate) mod test_engine_units;
pub(crate) mod test_evidence;
pub(crate) mod test_evidence_index;
pub(crate) mod test_evidence_query;
pub(crate) mod test_plan_table;
pub(crate) mod test_run_capacity;
pub(crate) mod usage;
pub(crate) mod usage_capture;

// Single process-global guard for every test in this binary that mutates
// process-wide env (HOME/USERPROFILE) or the current directory. Per-module
// guards do NOT serialize against each other, so refresh/restore tests could
// race on global HOME and write to the wrong dir. One shared mutex fixes that.
#[cfg(test)]
pub(crate) static ENV_GUARD: std::sync::Mutex<()> = std::sync::Mutex::new(());
