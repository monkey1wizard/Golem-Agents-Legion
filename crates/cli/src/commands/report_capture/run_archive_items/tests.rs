use super::*;

fn scope_with(files: &[(&str, &[u8])]) -> (tempfile::TempDir, BTreeSet<PathBuf>) {
    let temp = tempfile::tempdir().unwrap();
    let mut set = BTreeSet::new();
    for (name, bytes) in files {
        let path = temp.path().join(name);
        fs::write(&path, bytes).unwrap();
        set.insert(path);
    }
    (temp, set)
}

#[test]
fn screen_refuses_every_binary_with_its_size_before_any_walk() {
    let (_temp, files) = scope_with(&[
        ("a.txt", b"plain text\n"),
        ("b.bin", b"MZ\0\0binary one"),
        ("c.bin", b"\x7fELF\0\0\0binary two!"),
    ]);
    let error = screen_scope_binaries(&files).unwrap_err().to_string();
    assert!(
        error.contains("b.bin") && error.contains("(14 bytes)"),
        "{error}"
    );
    assert!(
        error.contains("c.bin") && error.contains("(18 bytes)"),
        "{error}"
    );
    assert!(!error.contains("a.txt"), "{error}");
    assert_eq!(error.matches("non-text archive source: ").count(), 2);
}

#[test]
fn screen_reads_only_the_first_block_and_leaves_unreadable_paths_to_the_full_check() {
    let mut late = vec![b'x'; BINARY_SCREEN_BYTES];
    late.extend_from_slice(b"\0tail");
    let (temp, mut files) = scope_with(&[("late.txt", late.as_slice())]);
    files.insert(temp.path().join("gone.txt"));
    assert!(screen_scope_binaries(&files).is_ok());
}

#[test]
fn scope_walk_gives_the_same_files_with_one_worker_and_many() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    for index in 0..40 {
        let dir = root.join(format!("d{}/e{}", index % 7, index % 3));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(format!("f{index}.txt")), "x").unwrap();
    }
    fs::create_dir_all(root.join("d1/target")).unwrap();
    fs::write(root.join("d1/target/skipped.txt"), "x").unwrap();
    fs::create_dir_all(root.join("d2/nested/.git")).unwrap();
    fs::write(root.join("d2/nested/skipped.txt"), "x").unwrap();
    let walk = |cores| {
        let mut files = BTreeSet::new();
        run_scope_files_workers(cores, &root, &root, &mut files).unwrap();
        files
    };
    let single = walk(1);
    assert_eq!(single.len(), 40);
    assert!(single.iter().all(|path| !path.ends_with("skipped.txt")));
    assert_eq!(walk(8), single);
}

#[test]
fn scope_walk_refuses_an_unreadable_directory_and_allows_a_missing_one() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let mut files = BTreeSet::new();
    run_scope_files_workers(4, &root, &root.join("absent"), &mut files).unwrap();
    assert!(files.is_empty());
    let plain = root.join("plain.txt");
    fs::write(&plain, "x").unwrap();
    assert!(run_scope_files_workers(4, &root, &plain, &mut files).is_err());
}

fn bodies_manifest(root: &Path) -> Value {
    let seal =
        |text: &str| archived_source(SourceClass::Live, Path::new("t"), text.as_bytes()).unwrap();
    let mut items = serde_json::Map::new();
    for index in 0..30 {
        let first = seal(&format!("first {index}"));
        let last = seal(&format!("last {index}"));
        let origin = |text: &str, sealed: &ArchivedSource| {
            json!({
                "recipe": {"inline": text},
                "source": format!("s{index}"),
                "original_sha256": sealed.original_sha256,
            })
        };
        items.insert(
            format!("item-{index:02}"),
            json!({
                "sha256": last.archived_sha256,
                "origins": [
                    // The first origin has another text, so only the last one matches.
                    origin(&format!("last {index}"), &first),
                    origin(&format!("last {index}"), &last),
                ],
            }),
        );
    }
    let _ = root;
    json!({"items": items})
}

#[test]
fn bodies_are_the_same_with_one_worker_and_many() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let mut manifest = bodies_manifest(&root);
    // Make the first origin of each item match its own digest too.
    for (_, item) in manifest["items"].as_object_mut().unwrap().iter_mut() {
        let last = item["origins"][1]["original_sha256"].clone();
        item["origins"][0]["original_sha256"] = last;
    }
    let single = run_archive_bodies_workers(1, &root, &root, &manifest).unwrap();
    let many = run_archive_bodies_workers(8, &root, &root, &manifest).unwrap();
    assert_eq!(single.len(), 30);
    assert_eq!(single, many);
    assert_eq!(single["item-07"], b"last 7");
}

#[test]
fn bodies_refuse_a_changed_source_and_an_item_without_origins_in_order() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let mut manifest = bodies_manifest(&root);
    for (_, item) in manifest["items"].as_object_mut().unwrap().iter_mut() {
        let last = item["origins"][1]["original_sha256"].clone();
        item["origins"][0]["original_sha256"] = last;
    }
    manifest["items"]["item-09"]["origins"][1]["recipe"] = json!({"inline": "changed"});
    manifest["items"]["item-20"]["origins"] = json!([]);
    for cores in [1, 8] {
        let error = run_archive_bodies_workers(cores, &root, &root, &manifest)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("archive source changed after selection: s9"),
            "{cores}: {error}"
        );
    }
    manifest["items"]["item-09"]["origins"][1]["recipe"] = json!({"inline": "last 9"});
    let error = run_archive_bodies_workers(8, &root, &root, &manifest)
        .unwrap_err()
        .to_string();
    assert!(error.contains("archive item lacks an origin"), "{error}");
}

/// Prints the time of the scope walk and of the bodies step on one worker and on every core.
/// Run it with `--ignored --nocapture`.
#[test]
#[ignore = "measurement, not a check"]
fn measure_scope_walk_and_bodies_by_worker_count() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    for dir in 0..600 {
        let path = root.join(format!("g{}/h{}", dir % 30, dir));
        fs::create_dir_all(&path).unwrap();
        for file in 0..30 {
            fs::write(path.join(format!("f{file}.json")), "{\"a\":1}").unwrap();
        }
    }
    let cores = std::thread::available_parallelism().map_or(1, usize::from);
    for workers in [1, cores] {
        let started = std::time::Instant::now();
        let mut files = BTreeSet::new();
        run_scope_files_workers(workers, &root, &root, &mut files).unwrap();
        println!(
            "scope_walk workers={workers} files={} ms={}",
            files.len(),
            started.elapsed().as_millis()
        );
    }
    let mut items = serde_json::Map::new();
    for index in 0..6000 {
        let text = format!(
            "{{\"token\":\"x\",\"n\":{index},\"pad\":\"{}\"}}",
            "p".repeat(2000)
        );
        let sealed = archived_source(SourceClass::Live, Path::new("t"), text.as_bytes()).unwrap();
        items.insert(
            format!("item-{index:05}"),
            json!({
                "sha256": sealed.archived_sha256,
                "origins": [{"recipe": {"inline": text}, "source": format!("s{index}"),
                    "original_sha256": sealed.original_sha256}],
            }),
        );
    }
    let manifest = json!({"items": items});
    for workers in [1, cores] {
        let started = std::time::Instant::now();
        let bodies = run_archive_bodies_workers(workers, &root, &root, &manifest).unwrap();
        println!(
            "bodies workers={workers} items={} ms={}",
            bodies.len(),
            started.elapsed().as_millis()
        );
    }
    println!("cores={cores}");
}

fn test_run_scope() -> (tempfile::TempDir, PathBuf, BTreeSet<PathBuf>) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let mut files = BTreeSet::new();
    for (relative, bytes) in [
        (
            ".dev/pipeline/s/task-one/Test-Runs/gal.exe",
            &b"MZ\x90\0exe"[..],
        ),
        (
            ".dev/pipeline/s/task-one/test-runs/tool",
            &b"\x7fELF\x02\x01\0\0"[..],
        ),
        (
            ".dev/pipeline/s/task-one/test-runs/mach",
            &b"\xcf\xfa\xed\xfe\x07"[..],
        ),
        (
            ".dev/pipeline/s/task-one/test-runs/log.txt",
            &b"plain\n"[..],
        ),
        (
            ".dev/pipeline/s/task-one/tp05-run/gal.exe",
            &b"MZ\x90\0exe"[..],
        ),
    ] {
        let path = root.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, bytes).unwrap();
        files.insert(path);
    }
    (temp, root, files)
}

#[test]
fn test_run_executables_nobody_names_are_left_out_and_listed() {
    let (_temp, root, mut files) = test_run_scope();
    let left = left_out_test_run_binaries(&root, &mut files, &BTreeSet::new());
    let labels: Vec<_> = left.iter().map(|entry| entry.label.as_str()).collect();
    assert_eq!(
        labels,
        [
            ".dev/pipeline/s/task-one/Test-Runs/gal.exe",
            ".dev/pipeline/s/task-one/test-runs/mach",
            ".dev/pipeline/s/task-one/test-runs/tool"
        ]
    );
    // Each entry keeps the digest and length that a later archive compares.
    assert_eq!(left[0].length, 7);
    assert_eq!(left[0].sha256, digest_bytes(b"MZ\x90\0exe"));
    // A text file under test-runs and an executable outside it both stay.
    assert!(files.iter().any(|path| path.ends_with("test-runs/log.txt")));
    assert!(files.iter().any(|path| path.ends_with("tp05-run/gal.exe")));
    assert_eq!(files.len(), 2);
}

#[test]
fn a_registered_test_run_executable_is_never_left_out() {
    let (_temp, root, mut files) = test_run_scope();
    let named = root.join(".dev/pipeline/s/task-one/test-runs/tool");
    let registered = BTreeSet::from([named.clone()]);
    let left = left_out_test_run_binaries(&root, &mut files, &registered);
    assert_eq!(left.len(), 2);
    assert!(files.contains(&named));
    // The part 1 screen then refuses the scope for it, as before.
    let error = screen_scope_binaries(&files).unwrap_err().to_string();
    assert!(
        error.contains("test-runs/tool") || error.contains("test-runs\\tool"),
        "{error}"
    );
}

#[test]
fn an_executable_outside_test_runs_is_refused_by_the_screen_after_the_left_out_step() {
    let (_temp, root, mut files) = test_run_scope();
    left_out_test_run_binaries(&root, &mut files, &BTreeSet::new());
    let error = screen_scope_binaries(&files).unwrap_err().to_string();
    assert!(error.contains("tp05-run"), "{error}");
    assert_eq!(error.matches("non-text archive source: ").count(), 1);
}
