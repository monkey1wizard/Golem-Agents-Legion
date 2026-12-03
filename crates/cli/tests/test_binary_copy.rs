//! Integration tests for the shared `gal` test binary copy.

mod common;

use std::path::{Path, PathBuf};

fn scratch_dir(label: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "gal-binary-copy-{label}-{}-{nanos}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn copy_dirs(target: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(target)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            path.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("gal-test-bin-")
        })
        .collect()
}

#[test]
fn binary_copy_reuses_one_dir_for_repeated_calls() {
    let target = scratch_dir("repeat");
    let src = Path::new(env!("CARGO_BIN_EXE_gal"));
    let first = common::stable_binary_copy(src, &target);
    let second = common::stable_binary_copy(src, &target);
    assert_eq!(first, second);
    assert_eq!(copy_dirs(&target).len(), 1);
    let _ = std::fs::remove_dir_all(&target);
}

#[test]
fn binary_copy_concurrent_calls_share_one_path() {
    let target = scratch_dir("threads");
    let src = Path::new(env!("CARGO_BIN_EXE_gal"));
    let paths: Vec<PathBuf> = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..4)
            .map(|_| scope.spawn(|| common::stable_binary_copy(src, &target)))
            .collect();
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    });
    assert!(paths.windows(2).all(|pair| pair[0] == pair[1]));
    let dirs = copy_dirs(&target);
    assert_eq!(dirs.len(), 1);
    let leftovers = std::fs::read_dir(&dirs[0])
        .unwrap()
        .filter(|entry| {
            let name = entry.as_ref().unwrap().file_name();
            name.to_string_lossy().ends_with(".tmp")
        })
        .count();
    assert_eq!(leftovers, 0);
    let _ = std::fs::remove_dir_all(&target);
}

#[test]
fn binary_copy_runs_version() {
    let target = scratch_dir("version");
    let copy = common::stable_binary_copy(Path::new(env!("CARGO_BIN_EXE_gal")), &target);
    let output = std::process::Command::new(&copy)
        .arg("--version")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let _ = std::fs::remove_dir_all(&target);
}

#[test]
fn binary_copy_test_gal_exe_dir_name_is_hashed() {
    let exe = common::test_gal_exe();
    if exe == Path::new(env!("CARGO_BIN_EXE_gal")) {
        return;
    }
    let name = exe.parent().unwrap().file_name().unwrap().to_string_lossy();
    let hash = name.strip_prefix("gal-test-bin-").unwrap();
    assert_eq!(hash.len(), 16, "{name}");
    assert!(hash
        .chars()
        .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
}
