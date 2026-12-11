//! The toolchain identity of a test run.

use std::path::Path;

pub use pipeline::support::toolchain::{toolchain_environment, ToolchainIdentity};

/// Reads the toolchain identity from the compiler again on every call, never through a cache.
/// The sysroot query goes to the capture of the test run, because a run keeps it as evidence.
pub fn read_toolchain_identity(repo: &Path) -> Result<ToolchainIdentity, String> {
    pipeline::support::toolchain::read_toolchain_identity(
        repo,
        Some(&|output| {
            crate::run::testrun_capture_process("sysroot", "rustc --print sysroot", output);
        }),
    )
}
