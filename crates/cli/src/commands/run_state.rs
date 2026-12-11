//! The state of one pipeline run as the command handlers read it: which plan a path names,
//! which run a receipt location is bound to, what the preflight pinned, who holds custody,
//! what the prompt records, and what an attempt of the run leaves behind. The handlers share
//! these readings and records, so they live in one place.

pub(crate) mod accepted_evidence;
pub(crate) mod attempt_log;
pub(crate) mod attempt_token;
pub(crate) mod attempt_usage;
pub(crate) mod audit_requirement;
pub(crate) mod bounded_record;
pub(crate) mod criterion_membership;
pub(crate) mod custody;
pub(crate) mod evidence_record;
pub(crate) mod git_fields;
pub(crate) mod log_dir;
pub(crate) mod orchestrator;
pub(crate) mod plan_input;
pub(crate) mod preflight_pin;
pub(crate) mod prompt_spec;
pub(crate) mod prompt_status;
pub(crate) mod run_binding;
