use std::path::{Path, PathBuf};
use std::{fs, process::Command};

use fs2::FileExt;
#[cfg(windows)]
use gal_foundation::validated_repo_path::FileIdentityToken;
use pipeline::support::worktree_root::strip_windows_verbatim_prefix;
use sha2::{Digest, Sha256};

#[derive(Debug)]
pub(crate) enum GenerationError {
    Io {
        operation: &'static str,
        path: PathBuf,
        message: String,
    },
    Build {
        status: String,
        stderr: String,
    },
    InvalidExisting {
        path: PathBuf,
        expected: String,
        observed: String,
    },
}

impl std::fmt::Display for GenerationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io {
                operation,
                path,
                message,
            } => write!(f, "{operation} {}: {message}", path.display()),
            Self::Build { status, stderr } => write!(f, "cargo build failed ({status}): {stderr}"),
            Self::InvalidExisting {
                path,
                expected,
                observed,
            } => write!(
                f,
                "existing generation {} has hash {observed}, expected {expected}",
                path.display()
            ),
        }
    }
}

fn io_error(operation: &'static str, path: &Path, error: std::io::Error) -> GenerationError {
    GenerationError::Io {
        operation,
        path: path.to_path_buf(),
        message: error.to_string(),
    }
}

fn sha256(path: &Path) -> Result<String, GenerationError> {
    let bytes = fs::read(path).map_err(|error| io_error("read executable", path, error))?;
    Ok(format!("{:x}", Sha256::digest(bytes)))
}

/// Build and publish a private executable generation for one canonical worktree.
pub(crate) fn build_private_generation(
    worktree: &Path,
    manifest: &Path,
) -> Result<PathBuf, GenerationError> {
    let worktree = fs::canonicalize(worktree)
        .map_err(|error| io_error("canonicalize worktree", worktree, error))?;
    let manifest = fs::canonicalize(manifest)
        .map_err(|error| io_error("canonicalize manifest", manifest, error))?;
    if !manifest.starts_with(&worktree) {
        return Err(GenerationError::Io {
            operation: "validate manifest containment",
            path: manifest,
            message: "manifest is outside the worktree".into(),
        });
    }

    let root = worktree.join("target/gal-pipeline");
    let cargo_target = root.join("cargo-target");
    let generations = root.join("bin");
    fs::create_dir_all(&cargo_target)
        .map_err(|error| io_error("create private Cargo target", &cargo_target, error))?;
    fs::create_dir_all(&generations)
        .map_err(|error| io_error("create generation directory", &generations, error))?;
    let lock_path = root.join("build.lock");
    let lock = fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .open(&lock_path)
        .map_err(|error| io_error("open build lock", &lock_path, error))?;
    lock.lock_exclusive()
        .map_err(|error| io_error("lock worktree build", &lock_path, error))?;

    let result = build_and_publish(&worktree, &manifest, &cargo_target, &generations);
    let unlock_result = FileExt::unlock(&lock)
        .map_err(|error| io_error("unlock worktree build", &lock_path, error));
    result.and_then(|path| {
        unlock_result?;
        Ok(path)
    })
}

fn build_and_publish(
    worktree: &Path,
    manifest: &Path,
    cargo_target: &Path,
    generations: &Path,
) -> Result<PathBuf, GenerationError> {
    let cargo_worktree = strip_windows_verbatim_prefix(worktree);
    let cargo_manifest = strip_windows_verbatim_prefix(manifest);
    let cargo_target_path = strip_windows_verbatim_prefix(cargo_target);
    let output = Command::new("cargo")
        .current_dir(cargo_worktree)
        .arg("build")
        .arg("--manifest-path")
        .arg(cargo_manifest)
        .arg("--bin")
        .arg("gal")
        .env("CARGO_TARGET_DIR", cargo_target_path)
        .output()
        .map_err(|error| io_error("start cargo build", Path::new("cargo"), error))?;
    if !output.status.success() {
        return Err(GenerationError::Build {
            status: output.status.to_string(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        });
    }

    #[cfg(windows)]
    let built = cargo_target.join("debug/gal.exe");
    #[cfg(not(windows))]
    let built = cargo_target.join("debug/gal");
    let digest = sha256(&built)?;
    let destination = generations.join(&digest);
    let executable_name = EXECUTABLE_NAME;
    let executable = destination.join(executable_name);

    if destination.exists() {
        let observed = sha256(&executable)?;
        if observed != digest {
            return Err(GenerationError::InvalidExisting {
                path: executable,
                expected: digest,
                observed,
            });
        }
        return Ok(executable);
    }

    let staging = generations.join(format!(".staging-{}-{}", std::process::id(), digest));
    if staging.exists() {
        fs::remove_dir_all(&staging)
            .map_err(|error| io_error("remove stale staging directory", &staging, error))?;
    }
    fs::create_dir(&staging)
        .map_err(|error| io_error("create staging directory", &staging, error))?;
    let staged_executable = staging.join(executable_name);
    let publish = (|| {
        fs::copy(&built, &staged_executable)
            .map_err(|error| io_error("copy executable to staging", &staged_executable, error))?;
        let staged_hash = sha256(&staged_executable)?;
        if staged_hash != digest {
            return Err(GenerationError::InvalidExisting {
                path: staged_executable.clone(),
                expected: digest.clone(),
                observed: staged_hash,
            });
        }
        fs::rename(&staging, &destination)
            .map_err(|error| io_error("publish immutable generation", &destination, error))?;
        Ok(executable.clone())
    })();
    if publish.is_err() && staging.exists() {
        let _ = fs::remove_dir_all(&staging);
    }
    publish
}

#[cfg(windows)]
const EXECUTABLE_NAME: &str = "gal.exe";
#[cfg(not(windows))]
const EXECUTABLE_NAME: &str = "gal";

// The integration tests that include this file call none of these, so they must not warn there.
#[allow(unused_imports)]
pub(crate) use retained::{
    private_generation_path, read_bound_executable, retain_executable, retained_executable_path,
};

#[allow(dead_code)]
mod retained {
    use super::*;

    fn is_sha256_hex(text: &str) -> bool {
        text.len() == 64
            && text
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    }

    /// Path where `worktree` publishes its private generation with `sha256`:
    /// `<worktree>/target/gal-pipeline/bin/<sha256>/gal[.exe]`.
    pub(crate) fn private_generation_path(worktree: &Path, sha256: &str) -> PathBuf {
        worktree
            .join("target/gal-pipeline/bin")
            .join(sha256)
            .join(EXECUTABLE_NAME)
    }

    /// Path of the read-only copy of the executable with `sha256` that outlives its worktree:
    /// `<git-common-dir>/gal/retained-bin/<sha256>/gal[.exe]`.
    pub(crate) fn retained_executable_path(common: &Path, sha256: &str) -> PathBuf {
        common
            .join("gal/retained-bin")
            .join(sha256)
            .join(EXECUTABLE_NAME)
    }

    /// Keep a read-only, hash-addressed copy of the bound executable at `source` below the Git common
    /// directory, so evidence bound to it can still be rehashed after its worktree is removed. An
    /// existing copy must hold the same bytes, and is never replaced.
    pub(crate) fn retain_executable(
        common: &Path,
        source: &Path,
        sha256: &str,
    ) -> Result<PathBuf, GenerationError> {
        let retained = retained_executable_path(common, sha256);
        let destination = retained
            .parent()
            .expect("a retained executable has a hash directory");
        if !is_sha256_hex(sha256) {
            return Err(GenerationError::Io {
                operation: "validate retained executable hash",
                path: destination.to_path_buf(),
                message: "not a lowercase SHA-256".into(),
            });
        }
        let check = |path: &Path| -> Result<(), GenerationError> {
            let observed = self::sha256(path)?;
            if observed != sha256 {
                return Err(GenerationError::InvalidExisting {
                    path: path.to_path_buf(),
                    expected: sha256.to_owned(),
                    observed,
                });
            }
            Ok(())
        };
        if destination.exists() {
            check(&retained)?;
            return Ok(retained);
        }
        check(source)?;
        let generations = destination.parent().expect("a hash directory has a parent");
        fs::create_dir_all(generations).map_err(|error| {
            io_error("create retained executable directory", generations, error)
        })?;
        let staging = generations.join(format!(".staging-{}-{sha256}", std::process::id()));
        if staging.exists() {
            fs::remove_dir_all(&staging)
                .map_err(|error| io_error("remove stale staging directory", &staging, error))?;
        }
        fs::create_dir(&staging)
            .map_err(|error| io_error("create staging directory", &staging, error))?;
        let staged = staging.join(EXECUTABLE_NAME);
        let publish = (|| {
            fs::copy(source, &staged)
                .map_err(|error| io_error("copy executable to staging", &staged, error))?;
            check(&staged)?;
            let mut permissions = fs::metadata(&staged)
                .map_err(|error| io_error("read staged executable", &staged, error))?
                .permissions();
            permissions.set_readonly(true);
            fs::set_permissions(&staged, permissions)
                .map_err(|error| io_error("make retained executable read-only", &staged, error))?;
            match fs::rename(&staging, destination) {
                Ok(()) => Ok(()),
                // Another process retained the same bytes first.
                Err(_) if destination.exists() => check(&retained),
                Err(error) => Err(io_error("publish retained executable", destination, error)),
            }
        })();
        if staging.exists() {
            let _ = make_writable_and_remove(&staging);
        }
        publish.map(|()| retained)
    }

    fn make_writable_and_remove(directory: &Path) -> std::io::Result<()> {
        for entry in fs::read_dir(directory)? {
            let path = entry?.path();
            let mut permissions = fs::metadata(&path)?.permissions();
            #[allow(clippy::permissions_set_readonly_false)]
            permissions.set_readonly(false);
            fs::set_permissions(&path, permissions)?;
        }
        fs::remove_dir_all(directory)
    }

    /// Bytes of the bound executable that evidence records at `recorded` with `sha256`. After its
    /// worktree is gone, the retained copy below `common` answers for it. The caller compares the
    /// bytes with `sha256`.
    pub(crate) fn read_bound_executable(
        recorded: &Path,
        sha256: &str,
        common: Option<&Path>,
    ) -> std::io::Result<Vec<u8>> {
        match fs::read(recorded) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => match common {
                Some(common) if is_sha256_hex(sha256) => {
                    fs::read(retained_executable_path(common, sha256))
                }
                _ => Err(error),
            },
            result => result,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ExecutionLane {
    Source,
    Downstream,
}

impl ExecutionLane {
    pub(crate) fn diagnostic(self) -> &'static str {
        match self {
            Self::Source => {
                "execution lane: source worktree; use its worktree-private GAL executable"
            }
            Self::Downstream => {
                "execution lane: downstream repository; use its approved GAL executable"
            }
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum IdentityError {
    Missing(PathBuf),
    Canonicalize {
        path: PathBuf,
        message: String,
    },
    CaseAlias {
        requested: PathBuf,
        canonical: PathBuf,
    },
    OutsideApprovedRoots(PathBuf),
    OtherWorktree(PathBuf),
    SymlinkOrJunctionEscape {
        path: PathBuf,
        canonical: PathBuf,
    },
}

impl std::fmt::Display for IdentityError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Missing(path) => write!(f, "path is missing: {}", path.display()),
            Self::Canonicalize { path, message } => {
                write!(f, "cannot canonicalize {}: {message}", path.display())
            }
            Self::CaseAlias {
                requested,
                canonical,
            } => write!(
                f,
                "case alias: {} resolves as {}",
                requested.display(),
                canonical.display()
            ),
            Self::OutsideApprovedRoots(path) => {
                write!(f, "path is outside approved roots: {}", path.display())
            }
            Self::OtherWorktree(path) => {
                write!(f, "path belongs to another worktree: {}", path.display())
            }
            Self::SymlinkOrJunctionEscape { path, canonical } => write!(
                f,
                "symlink or junction escape: {} resolves to {}",
                path.display(),
                canonical.display()
            ),
        }
    }
}

fn canonical(path: &Path) -> Result<PathBuf, IdentityError> {
    std::fs::canonicalize(path)
        .map(|resolved| normalize_windows_prefix(resolved))
        .map_err(|error| {
            if !path.exists() {
                IdentityError::Missing(path.to_path_buf())
            } else {
                IdentityError::Canonicalize {
                    path: path.to_path_buf(),
                    message: error.to_string(),
                }
            }
        })
}

fn normalize_windows_prefix(path: PathBuf) -> PathBuf {
    #[cfg(windows)]
    {
        let value = path.to_string_lossy();
        if let Some(stripped) = value.strip_prefix(r"\\?\") {
            return PathBuf::from(stripped);
        }
    }
    path
}

// `tests/usage_lifecycle.rs` includes this file with `#[path]` and calls it through this path.
#[allow(unused_imports)]
pub(crate) use pipeline::support::worktree_root::is_gal_source_checkout;

/// Render a path for execution bindings and receipts: drop the Windows
/// verbatim prefix, then use `/` separators. Every writer and comparer of
/// `ExecutionBinding` paths and receipt `executable_path` uses this form.
pub(crate) fn binding_path_text(path: &Path) -> String {
    strip_windows_verbatim_prefix(path)
        .to_string_lossy()
        .replace('\\', "/")
}

fn contains(root: &Path, path: &Path) -> bool {
    path.starts_with(root)
}

/// Checkouts that git registers for the repository containing `worktree`,
/// canonicalized. A directory outside any git repository has none.
fn registered_worktrees(worktree: &Path) -> Vec<PathBuf> {
    let Some(listing) = Command::new("git")
        .arg("-C")
        .arg(worktree)
        .args(["worktree", "list", "--porcelain"])
        .output()
        .ok()
        .filter(|output| output.status.success())
    else {
        return Vec::new();
    };
    String::from_utf8_lossy(&listing.stdout)
        .lines()
        .filter_map(|line| line.strip_prefix("worktree "))
        .filter_map(|path| canonical(Path::new(path)).ok())
        .collect()
}

/// The innermost registered checkout containing `path`, so a worktree nested
/// inside the primary checkout owns its own files.
fn owning_worktree<'a>(registered: &'a [PathBuf], path: &Path) -> Option<&'a PathBuf> {
    registered
        .iter()
        .filter(|root| contains(root, path))
        .max_by_key(|root| root.components().count())
}

/// True when `path` belongs to a different checkout of the same repository
/// than `worktree`, as registered by `git worktree list`.
fn is_other_worktree(path: &Path, worktree: &Path) -> bool {
    let registered = registered_worktrees(worktree);
    match owning_worktree(&registered, path) {
        Some(owner) => owning_worktree(&registered, worktree) != Some(owner),
        None => false,
    }
}

/// Accept an alternate absolute spelling only when each existing component
/// is reached without following a symlink or reparse point and both leaves
/// have the same filesystem identity.
#[cfg(windows)]
fn same_file_without_reparse_components(requested: &Path, canonical: &Path) -> bool {
    use std::os::windows::fs::MetadataExt;

    fn clean_components(path: &Path) -> bool {
        if !path.is_absolute() {
            return false;
        }
        let mut cumulative = PathBuf::new();
        for component in path.components() {
            cumulative.push(component.as_os_str());
            let Ok(metadata) = fs::symlink_metadata(&cumulative) else {
                return false;
            };
            if metadata.file_type().is_symlink() || metadata.file_attributes() & 0x400 != 0 {
                return false;
            }
        }
        true
    }

    if !clean_components(requested) || !clean_components(canonical) {
        return false;
    }
    let (Ok(requested_metadata), Ok(canonical_metadata)) = (
        fs::symlink_metadata(requested),
        fs::symlink_metadata(canonical),
    ) else {
        return false;
    };
    let (Ok(requested_identity), Ok(canonical_identity)) = (
        FileIdentityToken::from_path(requested, &requested_metadata),
        FileIdentityToken::from_path(canonical, &canonical_metadata),
    ) else {
        return false;
    };
    if requested_identity.volume_serial.is_none()
        || requested_identity.file_id.is_none()
        || canonical_identity.volume_serial.is_none()
        || canonical_identity.file_id.is_none()
    {
        return false;
    }
    requested_identity == canonical_identity
}

pub(crate) struct ExecutionIdentity {
    pub(crate) worktree: PathBuf,
    pub(crate) executable: PathBuf,
    pub(crate) approved_roots: Vec<PathBuf>,
    pub(crate) lane: ExecutionLane,
}

pub(crate) fn identify(
    worktree: &Path,
    executable: &Path,
    approved_roots: &[PathBuf],
) -> Result<ExecutionIdentity, IdentityError> {
    let canonical_worktree = canonical(worktree)?;
    let canonical_executable = canonical(executable)?;
    let canonical_roots = approved_roots
        .iter()
        .map(|root| canonical(root))
        .collect::<Result<Vec<_>, _>>()?;

    for (requested, resolved) in [
        (worktree, &canonical_worktree),
        (executable, &canonical_executable),
    ] {
        let requested_text = requested.to_string_lossy();
        let resolved_text = resolved.to_string_lossy();
        let case_changed_component =
            requested
                .components()
                .zip(resolved.components())
                .any(|(requested, resolved)| {
                    let requested = requested.as_os_str().to_string_lossy();
                    let resolved = resolved.as_os_str().to_string_lossy();
                    requested != resolved && requested.eq_ignore_ascii_case(&resolved)
                });
        if requested.is_absolute()
            && (requested_text.eq_ignore_ascii_case(&resolved_text) || case_changed_component)
            && requested != resolved
        {
            return Err(IdentityError::CaseAlias {
                requested: requested.to_path_buf(),
                canonical: resolved.clone(),
            });
        }
    }
    if executable.is_absolute() {
        let requested = normalize_windows_prefix(executable.to_path_buf());
        if requested != canonical_executable {
            #[cfg(windows)]
            if same_file_without_reparse_components(&requested, &canonical_executable) {
                // Containment and lane classification below use canonical paths.
            } else {
                return Err(IdentityError::SymlinkOrJunctionEscape {
                    path: executable.to_path_buf(),
                    canonical: canonical_executable,
                });
            }
            #[cfg(not(windows))]
            return Err(IdentityError::SymlinkOrJunctionEscape {
                path: executable.to_path_buf(),
                canonical: canonical_executable,
            });
        }
    }
    if !canonical_roots
        .iter()
        .any(|root| contains(root, &canonical_executable))
    {
        return Err(IdentityError::OutsideApprovedRoots(canonical_executable));
    }
    if is_other_worktree(&canonical_executable, &canonical_worktree) {
        return Err(IdentityError::OtherWorktree(canonical_executable));
    }
    let lane = if contains(&canonical_worktree, &canonical_executable) {
        ExecutionLane::Source
    } else {
        ExecutionLane::Downstream
    };
    Ok(ExecutionIdentity {
        worktree: canonical_worktree,
        executable: canonical_executable,
        approved_roots: canonical_roots,
        lane,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use pipeline::support::worktree_root::resolve_worktree_root;
    use tempfile::TempDir;

    #[test]
    fn cargo_paths_strip_windows_verbatim_prefix() {
        let path = Path::new(r"\\?\C:\worktree\target");
        #[cfg(windows)]
        assert_eq!(
            strip_windows_verbatim_prefix(path),
            PathBuf::from(r"C:\worktree\target")
        );
        #[cfg(not(windows))]
        assert_eq!(strip_windows_verbatim_prefix(path), path);
    }

    #[test]
    fn binding_path_text_strips_verbatim_prefix_and_uses_forward_slashes() {
        #[cfg(windows)]
        assert_eq!(
            binding_path_text(Path::new(r"\\?\C:\worktree\target\gal.exe")),
            "C:/worktree/target/gal.exe"
        );
        assert_eq!(
            binding_path_text(Path::new("/worktree/target/gal")),
            "/worktree/target/gal"
        );
    }

    #[test]
    fn retained_executable_answers_for_a_removed_generation() {
        let tmp = TempDir::new().unwrap();
        let common = tmp.path().join("common");
        let generation = tmp.path().join("worktree/target/gal-pipeline/bin/x/gal");
        fs::create_dir_all(generation.parent().unwrap()).unwrap();
        fs::write(&generation, b"bound bytes").unwrap();
        let digest = format!("{:x}", Sha256::digest(b"bound bytes"));

        assert!(matches!(
            retain_executable(&common, &generation, &"0".repeat(64)),
            Err(GenerationError::InvalidExisting { .. })
        ));
        assert!(retain_executable(&common, &generation, "not-a-hash").is_err());
        let retained = retain_executable(&common, &generation, &digest).unwrap();
        assert_eq!(retained, retained_executable_path(&common, &digest));
        assert!(fs::metadata(&retained).unwrap().permissions().readonly());
        // Retaining again keeps the same copy.
        assert_eq!(
            retain_executable(&common, &generation, &digest).unwrap(),
            retained
        );

        fs::remove_file(&generation).unwrap();
        assert_eq!(
            read_bound_executable(&generation, &digest, Some(&common)).unwrap(),
            b"bound bytes"
        );
        assert!(read_bound_executable(&generation, &digest, None).is_err());
        assert!(read_bound_executable(&generation, "../escape", Some(&common)).is_err());
        assert!(!common
            .join("gal/retained-bin")
            .read_dir()
            .unwrap()
            .any(|entry| entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(".staging")));
    }

    fn git(dir: &Path, args: &[&str]) -> bool {
        Command::new("git")
            .current_dir(dir)
            .args(args)
            .output()
            .is_ok_and(|output| output.status.success())
    }

    #[test]
    fn worktree_root_resolves_source_checkout_from_subdirectory() {
        let tmp = TempDir::new().unwrap();
        let root = fs::canonicalize(tmp.path()).unwrap();
        fs::create_dir_all(root.join("crates/cli")).unwrap();
        fs::write(
            root.join("crates/cli/Cargo.toml"),
            "[package]\nname = \"gal-cli\"\nversion = \"0.1.0\"\n",
        )
        .unwrap();
        let nested = root.join("docs/nested");
        fs::create_dir_all(&nested).unwrap();
        assert_eq!(resolve_worktree_root(&nested), root);
        assert_eq!(resolve_worktree_root(&root.join("crates")), root);
        assert_eq!(resolve_worktree_root(&root), root);
    }

    #[test]
    fn worktree_root_falls_back_to_git_toplevel_then_start() {
        let tmp = TempDir::new().unwrap();
        let repo = tmp.path().join("downstream");
        let nested = repo.join("src/deep");
        fs::create_dir_all(&nested).unwrap();
        assert!(git(&repo, &["init", "-q"]), "git init failed");
        let expected = strip_windows_verbatim_prefix(&fs::canonicalize(&repo).unwrap());
        assert_eq!(resolve_worktree_root(&nested), expected);

        let plain = tmp.path().join("plain");
        fs::create_dir_all(&plain).unwrap();
        if !git(&plain, &["rev-parse", "--show-toplevel"]) {
            assert_eq!(resolve_worktree_root(&plain), plain);
        }

        let unrelated = tmp.path().join("unrelated");
        fs::create_dir_all(unrelated.join("crates/cli")).unwrap();
        fs::write(
            unrelated.join("crates/cli/Cargo.toml"),
            "[package]\nname = \"unrelated-cli\"\n",
        )
        .unwrap();
        assert!(!is_gal_source_checkout(&unrelated));
    }

    #[test]
    fn pipeline_execution_classifies_source_and_downstream_lanes() {
        let tmp = TempDir::new().unwrap();
        let source = tmp.path().join("source");
        let downstream = tmp.path().join("downstream-repo");
        let downstream_bin = tmp.path().join("approved-bin");
        std::fs::create_dir_all(&source).unwrap();
        std::fs::create_dir_all(&downstream).unwrap();
        std::fs::create_dir_all(&downstream_bin).unwrap();
        let source_exe = source.join("gal");
        let downstream_exe = downstream_bin.join("gal");
        std::fs::write(&source_exe, "source").unwrap();
        std::fs::write(&downstream_exe, "downstream").unwrap();
        let identity = identify(&source, &source_exe, &[tmp.path().to_path_buf()]).unwrap();
        assert_eq!(identity.lane, ExecutionLane::Source);
        assert_eq!(
            identity.worktree,
            normalize_windows_prefix(std::fs::canonicalize(&source).unwrap())
        );
        assert_eq!(
            identity.executable,
            normalize_windows_prefix(std::fs::canonicalize(&source_exe).unwrap())
        );
        assert_eq!(
            identify(&downstream, &downstream_exe, &[tmp.path().to_path_buf()])
                .unwrap()
                .lane,
            ExecutionLane::Downstream
        );
        assert_eq!(
            ExecutionLane::Source.diagnostic(),
            "execution lane: source worktree; use its worktree-private GAL executable"
        );
        assert_eq!(
            ExecutionLane::Downstream.diagnostic(),
            "execution lane: downstream repository; use its approved GAL executable"
        );
        #[cfg(windows)]
        {
            let alias = source.join("long-directory-name-for-short-alias");
            std::fs::create_dir_all(&alias).unwrap();
            let alias_exe = alias.join("gal.exe");
            std::fs::write(&alias_exe, "source").unwrap();
            let short_path = Command::new("cmd")
                .args(["/C", "for %I in (%PATH_TO_SHORT%) do @echo %~sI"])
                .env("PATH_TO_SHORT", format!("\"{}\"", alias_exe.display()))
                .output()
                .expect("cmd must be available on Windows");
            assert!(short_path.status.success());
            let short_path = String::from_utf8(short_path.stdout).unwrap();
            let short_path = PathBuf::from(short_path.trim());
            assert_ne!(short_path, alias_exe);
            let identity = identify(&source, &short_path, &[tmp.path().to_path_buf()]).unwrap();
            assert_eq!(identity.lane, ExecutionLane::Source);

            let alias = PathBuf::from(source_exe.to_string_lossy().replace("source", "SOURCE"));
            assert!(matches!(
                identify(&source, &alias, &[tmp.path().to_path_buf()]),
                Err(IdentityError::CaseAlias { .. })
            ));
        }
    }

    #[test]
    fn pipeline_execution_rejects_missing_and_outside_root_paths() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().join("root");
        let outside = tmp.path().join("outside");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(&outside, "gal").unwrap();
        assert!(matches!(
            identify(&root, &root.join("missing"), &[root.clone()]),
            Err(IdentityError::Missing(_))
        ));
        assert!(matches!(
            identify(&root, &outside, &[root.clone()]),
            Err(IdentityError::OutsideApprovedRoots(_))
        ));
    }

    /// A primary checkout at `primary` with one commit and a linked worktree
    /// registered at `linked`.
    fn init_linked_worktree(primary: &Path, linked: &Path) {
        fs::create_dir_all(primary).unwrap();
        assert!(
            git(primary, &["init", "-q", "-b", "main"]),
            "git init failed"
        );
        assert!(
            git(
                primary,
                &[
                    "-c",
                    "user.email=fixture@example.invalid",
                    "-c",
                    "user.name=Fixture",
                    "-c",
                    "commit.gpgsign=false",
                    "commit",
                    "-q",
                    "--allow-empty",
                    "-m",
                    "base",
                ],
            ),
            "git commit failed"
        );
        assert!(
            git(
                primary,
                &[
                    "worktree",
                    "add",
                    "-q",
                    "-b",
                    "linked",
                    linked.to_str().unwrap()
                ],
            ),
            "git worktree add failed"
        );
    }

    #[test]
    fn pipeline_execution_ignores_worktrees_name_outside_registered_checkouts() {
        let tmp = TempDir::new().unwrap();
        let worktree = tmp.path().join("plain");
        let bin = tmp.path().join(".claude").join("worktrees").join("bin");
        fs::create_dir_all(&worktree).unwrap();
        fs::create_dir_all(&bin).unwrap();
        let exe = bin.join("gal");
        fs::write(&exe, "gal").unwrap();
        assert_eq!(
            identify(&worktree, &exe, &[tmp.path().to_path_buf()])
                .unwrap()
                .lane,
            ExecutionLane::Downstream
        );
    }

    #[test]
    fn pipeline_execution_accepts_own_exe_in_nested_linked_worktree() {
        let tmp = TempDir::new().unwrap();
        let primary = tmp.path().join("primary");
        let linked = primary.join(".claude").join("worktrees").join("linked");
        init_linked_worktree(&primary, &linked);
        let own_exe = linked.join("gal");
        fs::write(&own_exe, "gal").unwrap();
        assert_eq!(
            identify(&linked, &own_exe, &[tmp.path().to_path_buf()])
                .unwrap()
                .lane,
            ExecutionLane::Source
        );

        let primary_exe = primary.join("gal");
        fs::write(&primary_exe, "gal").unwrap();
        assert!(matches!(
            identify(&linked, &primary_exe, &[tmp.path().to_path_buf()]),
            Err(IdentityError::OtherWorktree(_))
        ));
        assert!(matches!(
            identify(&primary, &own_exe, &[tmp.path().to_path_buf()]),
            Err(IdentityError::OtherWorktree(_))
        ));
    }

    #[test]
    fn pipeline_execution_rejects_other_worktree_and_links() {
        let tmp = TempDir::new().unwrap();
        let first = tmp.path().join("first");
        let second = tmp.path().join("worktrees").join("second");
        init_linked_worktree(&first, &second);
        let exe = second.join("gal");
        std::fs::write(&exe, "gal").unwrap();
        assert!(matches!(
            identify(&first, &exe, &[tmp.path().to_path_buf()]),
            Err(IdentityError::OtherWorktree(_))
        ));
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let alias = first.join("linked-gal");
            symlink(&exe, &alias).unwrap();
            assert!(matches!(
                identify(&first, &alias, &[tmp.path().to_path_buf()]),
                Err(IdentityError::SymlinkOrJunctionEscape { .. })
            ));
        }
        #[cfg(windows)]
        {
            let link_root = first.join("junction");
            let status = std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(&link_root)
                .arg(&second)
                .status()
                .expect("cmd must be available on Windows");
            assert!(status.success(), "could not create junction fixture");
            let junction_exe = link_root.join("gal");
            assert!(matches!(
                identify(&first, &junction_exe, &[tmp.path().to_path_buf()]),
                Err(IdentityError::SymlinkOrJunctionEscape { .. })
            ));
        }
    }
}
