//! test-engine: the test engine behind `gal test-run`.
//!
//! Layering (`gal-foundation` ← `dispatch` ← `pipeline` ← `test-engine` ← `gal-cli`): this crate
//! selects the tests of a change, builds them, runs the units under the machine capacity and
//! records the evidence. It does not depend on the CLI crate, so the command handlers call
//! into it one way.

pub mod build;
pub mod capacity;
pub mod cargo_test_commands;
pub mod cli_reach;
pub mod contract_match;
pub mod evidence;
pub mod evidence_index;
pub mod evidence_query;
pub mod finalize_rounds;
pub mod full_suite;
pub mod operation_record;
pub mod precheck;
pub mod regression;
pub mod run;
pub mod selection;
pub mod toolchain;
pub mod units;

// One guard for every test of this crate that changes the environment or the current
// directory of the process, because a guard per module would not keep two modules apart.
#[cfg(test)]
pub(crate) static ENV_GUARD: std::sync::Mutex<()> = std::sync::Mutex::new(());
