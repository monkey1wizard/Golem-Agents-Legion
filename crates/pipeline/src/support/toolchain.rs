//! The identity of the Rust toolchain that test units use, and the variables a test process
//! needs to reach that toolchain.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// The toolchain variables `cargo test` passes to test processes through the
/// rustup proxy. Without them a test that sets its own HOME cannot run
/// `rustc` or `cargo`, because rustup then finds no default toolchain.
pub fn toolchain_environment(repo: &Path) -> &'static [(&'static str, PathBuf)] {
    static ENVIRONMENT: std::sync::OnceLock<Vec<(&'static str, PathBuf)>> =
        std::sync::OnceLock::new();
    ENVIRONMENT.get_or_init(|| {
        let Ok(output) = Command::new("rustc")
            .current_dir(repo)
            .args(["--print", "sysroot"])
            .output()
        else {
            return Vec::new();
        };
        let sysroot = PathBuf::from(String::from_utf8_lossy(&output.stdout).trim());
        let mut environment = Vec::new();
        if let (Some(name), Some(toolchains)) = (sysroot.file_name(), sysroot.parent()) {
            if toolchains.file_name().is_some_and(|n| n == "toolchains") {
                environment.push(("RUSTUP_TOOLCHAIN", PathBuf::from(name)));
                if let Some(home) = toolchains.parent() {
                    environment.push(("RUSTUP_HOME", home.to_path_buf()));
                }
            }
        }
        let cargo = sysroot
            .join("bin")
            .join(format!("cargo{}", std::env::consts::EXE_SUFFIX));
        if cargo.is_file() {
            environment.push(("CARGO", cargo));
        }
        environment
    })
}

/// Digest of the compiler a unit actually uses, plus its host triple.
pub struct ToolchainIdentity {
    pub digest: String,
    pub host: String,
}

/// A callback that receives the result of the sysroot query.
pub type SysrootCapture<'a> = &'a dyn Fn(&std::io::Result<Output>);

/// Reads the toolchain identity from the compiler again on every call, never through a cache.
/// The compiler is `RUSTC` when set and runs under the same toolchain environment as units.
/// `capture_sysroot` receives the result of the sysroot query before it is judged, so a caller
/// can keep it as evidence of a run.
pub fn read_toolchain_identity(
    repo: &Path,
    capture_sysroot: Option<SysrootCapture<'_>>,
) -> Result<ToolchainIdentity, String> {
    use sha2::{Digest, Sha256};
    let program = std::env::var_os("RUSTC")
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "rustc".into());
    let read = |args: &[&str]| -> Result<String, String> {
        let mut command = Command::new(&program);
        command.current_dir(repo).args(args);
        for (key, value) in toolchain_environment(repo) {
            if std::env::var_os(key).is_none() {
                command.env(key, value);
            }
        }
        let output = command.output();
        if args == ["--print", "sysroot"] {
            if let Some(capture) = capture_sysroot {
                capture(&output);
            }
        }
        let output = output.map_err(|error| format!("cannot run the compiler: {error}"))?;
        if !output.status.success() {
            return Err(format!(
                "compiler {} failed: {}",
                args.join(" "),
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    };
    let version = read(&["-vV"])?;
    let sysroot = read(&["--print", "sysroot"])?;
    let host = version
        .lines()
        .find_map(|line| line.strip_prefix("host:"))
        .map(|host| host.trim().to_owned())
        .unwrap_or_default();
    let digest = format!(
        "{:x}",
        Sha256::digest(format!("{version}\n{}", sysroot.trim()).as_bytes())
    );
    Ok(ToolchainIdentity { digest, host })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn read_toolchain_identity_hands_the_sysroot_query_to_the_callback_once() {
        let repo = std::env::current_dir().unwrap();
        let calls = Cell::new(0);
        let capture = |output: &std::io::Result<Output>| {
            assert!(output.is_ok());
            calls.set(calls.get() + 1);
        };
        let with = read_toolchain_identity(&repo, Some(&capture)).unwrap();
        assert_eq!(calls.get(), 1);
        let without = read_toolchain_identity(&repo, None).unwrap();
        assert_eq!(with.digest, without.digest);
        assert!(!with.host.is_empty());
    }
}
