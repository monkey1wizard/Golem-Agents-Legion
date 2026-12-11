#[test]
fn captured_process_output_is_a_log_under_the_stages_or_units_of_a_test_run() {
    use std::path::Path;
    for path in [
        ".dev/pipeline/p/test-runs/run-1/stages/00-00-metadata/stdout.log",
        ".dev/pipeline/p/test-runs/run-1/stages/00-00-metadata/stderr.log",
        ".dev/pipeline/test-runs/run-1/units/unit-001/stdout.log",
    ] {
        assert!(super::captured_process_output(Path::new(path)), "{path}");
    }
    for path in [
        ".dev/pipeline/p/test-runs/run-1/run.json",
        ".dev/pipeline/p/test-runs/run-1/stages/00-00-metadata/stage.json",
        ".dev/pipeline/p/stages/00-00-metadata/stdout.log",
        ".dev/pipeline/p/units/unit-001/stderr.log",
        ".dev/pipeline/p/stdout.log",
    ] {
        assert!(!super::captured_process_output(Path::new(path)), "{path}");
    }
}

#[test]
fn report_boundary_collector_covers_only_absent_archived_files() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let removed_file = root.join("removed.log");
    let present = root.join("present.log");
    fs::write(&present, "present").unwrap();
    let digest = digest_bytes(b"archived");
    let members = [&removed_file, &present].map(|path| {
        let source = ArchivedSource {
            class: SourceClass::Live,
            path: path.to_path_buf(),
            original_sha256: Some(digest.clone()),
            original_length: 8,
            content: None,
            archived_sha256: Some(digest.clone()),
        };
        (
            (path.to_path_buf(), ARCHIVED_CANDIDATE, Some(digest.clone())),
            source,
        )
    });
    let mut sources = RemovedSources {
        prior: None,
        referenced: members.into_iter().collect(),
        origin: None,
    };
    let named = |sources: &RemovedSources<'_>| {
        sources
            .referenced
            .iter()
            .filter(|((_, label, _), _)| *label != ARCHIVED_CANDIDATE)
            .map(|(_, source)| source.clone())
            .collect::<Vec<_>>()
    };
    let other = digest_bytes(b"other");
    // A present file, a different digest and an unlisted path keep the existing rules.
    assert!(!sources.refer(&present, None).unwrap());
    assert!(!sources.refer(&removed_file, Some(&other)).unwrap());
    assert!(!sources.refer(&root.join("unlisted.log"), None).unwrap());
    assert!(named(&sources).is_empty());
    assert!(sources.refer(&removed_file, Some(&digest)).unwrap());
    assert!(sources.refer(&removed_file, None).unwrap());
    let kept = named(&sources);
    assert_eq!(kept.len(), 1);
    assert!(kept[0].content.is_none());
}

#[test]
fn prior_proof_validation() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    assert!(std::process::Command::new("git")
        .current_dir(&root)
        .args(["init", "-q"])
        .status()
        .unwrap()
        .success());
    let common = root.join(".git");
    let archive = archive_root(&common);
    for directory in ["proofs", "verified", "revoked", "closures"] {
        fs::create_dir_all(archive.join(directory)).unwrap();
    }
    let source = root.join("removed-worktree");
    let held = source.join("held.md");
    let marker = archive.join("closures/prior.json");
    fs::write(&marker, "closure").unwrap();
    let publish = |change: &dyn Fn(&mut ArchiveProof)| {
        let mut proof = ArchiveProof {
            schema_version: ARCHIVE_SCHEMA,
            run_id: "run".into(),
            source_worktree: source.clone(),
            boundary: "worktree-remove".into(),
            plan: source.join("plan.md"),
            scope: "plan".into(),
            source_set_id: String::new(),
            terminal_operation_id: "archive-operation".into(),
            prior_proof: None,
            redaction_rule_version: "archive-redaction-v1".into(),
            redaction_scope: "all".into(),
            closure_markers: BTreeMap::from([(marker.clone(), digest_bytes(b"closure"))]),
            archive_set: vec![archived_source(SourceClass::Live, &held, b"held\n").unwrap()],
            to_delete_set: BTreeSet::new(),
            collector_versions: json!({}),
        };
        change(&mut proof);
        proof.source_set_id = source_set_digest(ARCHIVE_SCHEMA, &proof.archive_set).unwrap();
        let bytes = archive_json(&proof.to_value()).unwrap();
        let id = digest_bytes(&bytes);
        fs::write(archive.join("proofs").join(format!("{id}.json")), bytes).unwrap();
        let verified = archive_json(&verified_record(&id, &proof)).unwrap();
        fs::write(
            archive.join("verified").join(format!("{id}.json")),
            verified,
        )
        .unwrap();
        id
    };
    let validate = |id: &str| validated_prior_proof(&common, &root, "run", "plan", id);
    let good = publish(&|_| {});
    assert!(validate(&good).is_ok());
    let wrong: [&dyn Fn(&mut ArchiveProof); 7] = [
        &|proof| proof.run_id = "other".into(),
        &|proof| proof.scope = "other".into(),
        &|proof| proof.boundary = "pipeline-clean".into(),
        &|proof| proof.source_worktree = root.clone(),
        &|proof| proof.closure_markers.clear(),
        &|proof| {
            proof.closure_markers =
                BTreeMap::from([(root.join("outside"), digest_bytes(b"closure"))])
        },
        &|proof| {
            proof.closure_markers = BTreeMap::from([(marker.clone(), digest_bytes(b"earlier"))])
        },
    ];
    for (index, change) in wrong.into_iter().enumerate() {
        assert!(validate(&publish(change)).is_err(), "{index}");
    }
    let record = format!("{good}.json");
    let verified = archive.join("verified").join(&record);
    let saved = fs::read(&verified).unwrap();
    fs::write(&verified, "{}").unwrap();
    assert!(validate(&good).is_err());
    fs::remove_file(&verified).unwrap();
    assert!(validate(&good).is_err());
    fs::write(&verified, saved).unwrap();
    fs::write(archive.join("revoked").join(&record), "{}").unwrap();
    assert!(validate(&good).is_err());
    fs::remove_file(archive.join("revoked").join(&record)).unwrap();

    // Without a local association only a valid prior proof binds the run.
    let bind = |prior: Option<&str>| {
        closeout_prior_proof(&common, &root, "run", "plan", prior).map(|_| ())
    };
    assert!(bind(None).is_err());
    assert!(bind(Some(&good)).is_ok());
    let receipt = root.join(".dev/pipeline/plan/preflight.receipt.md");
    fs::create_dir_all(receipt.parent().unwrap()).unwrap();
    fs::write(&receipt, "run_id: other\n").unwrap();
    assert!(bind(Some(&good)).is_err());

    // A removed path is taken only from the prior proof and only with a held digest.
    let prior = validate(&good).unwrap();
    let mut removed = RemovedSources {
        prior: Some(&prior),
        referenced: BTreeMap::new(),
        origin: None,
    };
    assert!(removed
        .refer(&held, Some(&digest_bytes(b"held\n")))
        .unwrap());
    assert!(removed.refer(&held, None).unwrap());
    assert_eq!(removed.referenced.len(), 1);
    assert!(removed.refer(&held, Some(&digest_bytes(b"other"))).is_err());
    assert!(removed.refer(&source.join("unknown.md"), None).is_err());
    assert!(!removed.refer(&root.join("held.md"), None).unwrap());
    // Relative paths of a record the prior proof holds belong to the removed worktree.
    removed.enter_record(&root.join("record.json"), b"held\n");
    assert_eq!(removed.locate(&root, "held.md"), root.join("held.md"));
    removed.enter_record(&held, b"held\n");
    assert_eq!(removed.locate(&root, "held.md"), held);
    assert_eq!(
        removed.locate(&root, root.join("held.md").to_str().unwrap()),
        root.join("held.md")
    );
    fs::create_dir_all(&source).unwrap();
    assert!(!removed.refer(&held, None).unwrap());

    fs::write(archive.join("proofs").join(&record), "{}").unwrap();
    assert!(validate(&good).is_err());
}
#[test]
fn finalize_writer_requires_end() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    assert!(std::process::Command::new("git")
        .current_dir(&root)
        .args(["init", "-q"])
        .status()
        .unwrap()
        .success());
    let common = root.join(".git");
    let operation = begin(
        &common,
        BeginInput {
            phase: "finalize".into(),
            invocation_id: "finalize-run".into(),
            run_id: Some("finalize-run".into()),
            worktree: root.clone(),
            host: "claude".into(),
            host_session: None,
            owner_pid: None,
            plan_scope: None,
        },
    )
    .unwrap()
    .operation_id;
    let selected = archive_evidence_entries(&common, &root, "finalize-run", "finalize").unwrap();
    let stopped = || archive_writers_stopped(&common, &selected, &root, "finalize");
    assert!(stopped()
        .unwrap_err()
        .to_string()
        .contains(&format!("active writer: {operation}")));
    end(&common, &operation, "completed", None, None).unwrap();
    stopped().unwrap();
}
#[test]
fn gate_scope_uses_resolved_target() {
    let mut written = Vec::new();
    let captured = probe_gate_scope("closed", |scope, receipt| {
        let result: Result<(), std::io::Error> = write_gate_receipt(
            "gate",
            "mode",
            Path::new(receipt),
            "body",
            Some(scope),
            || Ok(()),
        );
        written.push(result.is_ok());
    });
    assert_eq!(captured, [false, true]);
    assert_eq!(written, [true, true]);
}
#[test]
fn capture_target_policy() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    assert!(std::process::Command::new("git")
        .current_dir(&root)
        .args(["init", "-q"])
        .status()
        .unwrap()
        .success());
    let common = root.join(".git");
    let closures = archive_root(&common).join("closures");
    fs::create_dir_all(&closures).unwrap();
    fs::write(
        closures.join("closed.json"),
        json!({"source_worktree":root,"scope":"closed","boundary":"pipeline-clean"}).to_string(),
    )
    .unwrap();
    let open = |scope: Option<&str>| {
        begin(
            &common,
            BeginInput {
                phase: "gate".into(),
                invocation_id: format!("{scope:?}"),
                run_id: None,
                worktree: root.clone(),
                host: "gal".into(),
                host_session: None,
                owner_pid: None,
                plan_scope: scope.map(str::to_owned),
            },
        )
    };
    assert!(open(Some("closed")).is_err());
    assert!(open(Some("open")).is_ok());
    assert!(open(None).is_ok());

    let plans = root.join(".dev/plans");
    fs::create_dir_all(&plans).unwrap();
    for scope in ["closed", "open"] {
        fs::write(plans.join(format!("{scope}.prompt.md")), "# Plan\n").unwrap();
    }
    for (scope, observed) in [("closed", false), ("open", true), ("missing", false)] {
        let prompt = PathBuf::from(format!(".dev/plans/{scope}.prompt.md"));
        let observation = PipelineObservation::start(&root, &prompt, json!({}));
        assert_eq!(
            root.join(".dev/pipeline").join(scope).exists(),
            observed,
            "{scope}"
        );
        if scope != "missing" {
            assert_eq!(observation.is_some(), observed, "{scope}");
        }
    }
}
#[test]
fn pipeline_terminal_decisions() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    assert!(std::process::Command::new("git")
        .current_dir(&root)
        .args(["init", "-q"])
        .status()
        .unwrap()
        .success());
    let common = root.join(".git");
    let receipt = root.join(".dev/pipeline/terminal/preflight.receipt.md");
    let open = |invocation: &str| {
        begin(
            &common,
            BeginInput {
                phase: "pipeline".into(),
                plan_scope: None,
                invocation_id: invocation.into(),
                run_id: Some("terminal-run".into()),
                worktree: root.clone(),
                host: "gal".into(),
                host_session: None,
                owner_pid: None,
            },
        )
        .unwrap()
        .operation_id
    };
    let finish = |stop| end_pipeline_operation(&common, &receipt, "terminal-run", stop).unwrap();
    assert_eq!(finish(None), None);

    let first = open("first");
    assert_eq!(
        open("checkpoint"),
        first,
        "an unfinished operation is reused"
    );
    assert_eq!(finish(Some("retry-ceiling")), Some(first.clone()));
    assert_eq!(finish(Some("retry-ceiling")), None);
    end(&common, &first, "stopped", None, Some("retry-ceiling")).unwrap();
    for (status, reason) in [("stopped", Some("design-defect")), ("completed", None)] {
        assert!(end(&common, &first, status, None, reason)
            .unwrap_err()
            .to_string()
            .contains("already ended with different content"));
    }
    assert!(end(&common, &first, "stopped", None, Some("unlisted")).is_err());

    let second = open("resumed");
    assert_ne!(second, first, "a terminal stop needs a new operation");
    assert_eq!(finish(None), Some(second.clone()));
    let record = EvidenceStore::open(&common)
        .unwrap()
        .read(&entry_id(&second).unwrap(), &format!("{second}-end"))
        .unwrap();
    assert_eq!(record.content["status"], "completed");
    assert!(record.content["reason"].is_null());
}
/// Writes one host attempt of the scope and returns its manifest and shared snapshot.
fn host_attempt_files(
    root: &Path,
    attempt: &str,
    task: &str,
    phase: &str,
    terminal: &str,
    snapshot_bytes: &str,
) -> (PathBuf, PathBuf) {
    use dispatch::host_attempt_state::HostAttemptState;

    let directory = root.join(".dev/pipeline/scope").join(task);
    let attempts = directory.join("host-attempts");
    fs::create_dir_all(&attempts).unwrap();
    fs::create_dir_all(root.join(".dev/plans")).unwrap();
    let prompt = root.join(".dev/plans/scope.prompt.md");
    fs::write(&prompt, "# Plan\n").unwrap();
    let snapshot = directory.join(format!("{task}-{phase}.prompt.bak"));
    let spec = attempts.join(format!("{attempt}.spec.md"));
    let log = attempts.join(format!("{attempt}.log.md"));
    let manifest = attempts.join(format!("{attempt}.json"));
    let state: HostAttemptState = serde_json::from_value(json!({
        "attempt_id": attempt,
        "worktree": root,
        "prompt": prompt,
        "task": task,
        "phase": phase,
        "profile": "legacy_interactive",
        "run_id": "run",
        "host": "codex",
        "mode": "host-subagent",
        "spec_path": spec,
        "spec_sha256": digest_bytes(b"spec"),
        "receipt_path": directory.join("receipt.md"),
        "log_path": log,
        "snapshot_path": snapshot,
        "snapshot_sha256": digest_bytes(snapshot_bytes.as_bytes()),
        "started_at": "2026-11-13T10:00:00.000Z",
        "model": "test-model",
    }))
    .unwrap();
    fs::write(&manifest, state.encode_immutable().unwrap()).unwrap();
    fs::write(directory.join("receipt.md"), "receipt").unwrap();
    fs::write(&spec, "spec").unwrap();
    fs::write(&snapshot, snapshot_bytes).unwrap();
    fs::write(
            &log,
            format!(
                "GAL-DISPATCH-LOG v1\ntimestamp_start: {}\nattempt_id: {attempt}\nexecutor: host-subagent\nhost: codex\nphase: {phase}\ntask_id: {task}\nterminal_state: {terminal}\n---STDOUT---\n",
                state.started_at
            ),
        )
        .unwrap();
    (manifest, snapshot)
}

fn collect_host_sources(root: &Path) -> Result<CollectedSources, CaptureError> {
    archive_source_files(
        &root.join(".git"),
        root,
        "run",
        "scope",
        &BTreeSet::new(),
        ARCHIVE_SCHEMA,
        None,
    )
}

#[test]
fn finalize_review_host_attempt_archive_accepts() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    fs::create_dir_all(root.join(".git")).unwrap();
    let review = "finalize-review";
    let (abandoned, review_snapshot) =
        host_attempt_files(&root, "host_1_1", review, review, "abandoned", "review");
    let (first, _) = host_attempt_files(&root, "host_1_2", "task-a", "test", "abandoned", "one");
    let (second, shared) =
        host_attempt_files(&root, "host_1_3", "task-a", "test", "completed", "two");
    let (implement, _) = host_attempt_files(
        &root,
        "host_1_4",
        "task-a",
        "implement",
        "completed",
        "three",
    );
    let (audit, _) = host_attempt_files(&root, "host_1_5", "task-a", "audit", "completed", "four");

    let collected = collect_host_sources(&root).unwrap();

    // The abandoned review attempt never wrote its receipt.
    let unwritten = review_snapshot.with_file_name("receipt.md");
    fs::remove_file(&unwritten).unwrap();

    let collected_paths = collect_host_sources(&root).unwrap().files;
    assert!(!collected_paths.contains(&unwritten));
    for path in [
        &abandoned,
        &first,
        &second,
        &implement,
        &audit,
        &review_snapshot,
        &shared,
    ] {
        assert!(collected.files.contains(path), "{path:?}");
    }
    assert!(collected.historical.is_empty());
    let items = read_archive_sources(&collected).unwrap();
    let archived: Vec<_> = items.iter().filter(|item| item.path == shared).collect();
    assert_eq!(archived.len(), 1);
    assert_eq!(archived[0].class, SourceClass::Live);
    assert_eq!(archived[0].original_sha256, Some(digest_bytes(b"two")));
    let manifest = items.iter().find(|item| item.path == first).unwrap();
    assert!(manifest
        .content
        .as_ref()
        .unwrap()
        .contains(&digest_bytes(b"one")));
}

#[test]
fn finalize_review_host_attempt_archive_refuses() {
    let review = "finalize-review";
    for (case, expected) in [
        ("review-task", "identity mismatch"),
        ("review-phase", "identity mismatch"),
        ("claim", "close claim"),
        ("review-started", "not terminated"),
        ("started-snapshot", "digest mismatch"),
        ("spec", "digest mismatch"),
        ("review-completed-receipt", "uncovered registered source"),
        (
            "review-abandoned-other-record",
            "uncovered registered source",
        ),
        ("task-abandoned-receipt", "uncovered registered source"),
    ] {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        fs::create_dir_all(root.join(".git")).unwrap();
        let (task, phase) = match case {
            "review-task" => (review, "test"),
            "review-phase" => ("task-a", review),
            "started-snapshot" | "spec" | "task-abandoned-receipt" => ("task-a", "test"),
            _ => (review, review),
        };
        let terminal = if case.contains("started") {
            "started"
        } else if case.contains("abandoned") {
            "abandoned"
        } else {
            "completed"
        };
        let (manifest, snapshot) =
            host_attempt_files(&root, "host_1_1", task, phase, terminal, "snapshot");
        match case {
            "claim" => fs::create_dir(manifest.with_extension("close-claim")).unwrap(),
            "started-snapshot" => fs::write(snapshot, "later").unwrap(),
            "spec" => {
                fs::write(manifest.with_extension("spec.md"), "changed").unwrap();
            }
            "review-completed-receipt" | "task-abandoned-receipt" => {
                fs::remove_file(snapshot.with_file_name("receipt.md")).unwrap();
            }
            // Another record naming the unwritten receipt still refuses.
            "review-abandoned-other-record" => {
                let receipt = snapshot.with_file_name("receipt.md");
                fs::remove_file(&receipt).unwrap();
                fs::write(
                    snapshot.with_file_name("other.json"),
                    json!({"receipt_path":receipt}).to_string(),
                )
                .unwrap();
            }
            _ => {}
        }
        let error = collect_host_sources(&root).err().unwrap().to_string();
        assert!(error.contains(expected), "{case}: {error}");
    }
}

#[test]
fn report_boundary_proof_keeps_digests_only() {
    let source = |content: Option<&str>| ArchivedSource {
        class: SourceClass::Live,
        path: PathBuf::from("plan.md"),
        original_sha256: Some(digest_bytes(b"plan")),
        original_length: 4,
        content: content.map(str::to_owned),
        archived_sha256: Some(digest_bytes(b"plan")),
    };
    let proof = |schema_version: u32, content: Option<&str>| {
        let archive_set = vec![source(content)];
        ArchiveProof {
            schema_version,
            run_id: "run".into(),
            source_worktree: PathBuf::from("root"),
            boundary: "pipeline-clean".into(),
            plan: PathBuf::from("plan.md"),
            scope: "plan".into(),
            source_set_id: source_set_digest(schema_version, &archive_set).unwrap(),
            terminal_operation_id: "archive-op".into(),
            prior_proof: None,
            redaction_rule_version: "archive-redaction-v1".into(),
            redaction_scope: "all".into(),
            closure_markers: BTreeMap::new(),
            archive_set,
            to_delete_set: BTreeSet::new(),
            collector_versions: json!({}),
        }
        .to_value()
    };
    let boundary = ArchiveProof::from_value(proof(3, None)).unwrap();
    assert!(holds_source(&boundary, &boundary.archive_set[0]));
    assert!(ArchiveProof::from_value(proof(3, Some("plan"))).is_err());
    assert!(ArchiveProof::from_value(proof(2, None)).is_err());
    let full = ArchiveProof::from_value(proof(2, Some("plan"))).unwrap();
    assert!(full.schema_version < BOUNDARY_SCHEMA);
}

#[test]
fn link_descriptor_compatibility() {
    use gal_foundation::platform::create_dir_link;

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    // Link creation on Windows needs paths without the verbatim prefix.
    let scope = temp.path().join("scope");
    let task = scope.join("task");
    let auxiliary = task.join("red-proof");
    fs::create_dir_all(&auxiliary).unwrap();
    fs::create_dir_all(temp.path().join("first")).unwrap();
    fs::create_dir_all(temp.path().join("second")).unwrap();
    let link = auxiliary.join("current");
    create_dir_link(&temp.path().join("first"), &link).unwrap();

    // Only a task whose recorded attempts all terminated may hold the node.
    let log = task.join("attempt.log");
    let refused = || check_auxiliary_link(&scope, &link).unwrap_err().to_string();
    assert!(refused().contains("undeterminable"));
    fs::write(&log, "GAL-DISPATCH-LOG v1\nterminal_state:  started\n").unwrap();
    assert!(refused().contains("nonterminated"));
    fs::write(
        &log,
        "GAL-DISPATCH-LOG v1\nterminal_state:  completed\n---STDOUT---\n",
    )
    .unwrap();
    check_auxiliary_link(&scope, &link).unwrap();
    fs::create_dir_all(task.join("host-attempts")).unwrap();
    fs::write(task.join("host-attempts/host.json"), "{}").unwrap();
    assert!(refused().contains("undeterminable"));
    fs::remove_file(task.join("host-attempts/host.json")).unwrap();
    for outside in [
        auxiliary.clone(),
        task.join("current"),
        scope.join("current"),
    ] {
        assert!(
            check_auxiliary_link(&scope, &outside).is_err(),
            "{outside:?}"
        );
    }

    let node = read_link_node(&link).unwrap();
    assert!(LINK_KINDS.contains(&node.kind));
    assert!(read_link_node(&auxiliary).is_err());
    let item = node.archived(&link).unwrap();
    assert_eq!(item.original_sha256, Some(node.original_digest()));
    node.remove(&link).unwrap();
    create_dir_link(&temp.path().join("second"), &link).unwrap();
    assert_ne!(
        read_link_node(&link).unwrap().original_digest(),
        node.original_digest()
    );

    let proof = |schema_version, item| ArchiveProof {
        schema_version,
        run_id: "run".into(),
        source_worktree: root.clone(),
        boundary: "pipeline-clean".into(),
        plan: root.join("plan.md"),
        scope: "scope".into(),
        source_set_id: String::new(),
        terminal_operation_id: "archive-operation".into(),
        prior_proof: None,
        redaction_rule_version: "archive-redaction-v1".into(),
        redaction_scope: "all".into(),
        closure_markers: BTreeMap::new(),
        archive_set: vec![item],
        to_delete_set: BTreeSet::new(),
        collector_versions: json!({}),
    };
    let plain = archived_source(SourceClass::Live, &root.join("plan.md"), b"plain\n").unwrap();
    let old = proof(1, plain).to_value();
    let reread = ArchiveProof::from_value(old.clone()).unwrap();
    assert_eq!(reread.to_value(), old);
    assert_eq!(
        source_set_digest(1, &reread.archive_set).unwrap(),
        digest_bytes(
            &archive_json(&json!([[
                root.join("plan.md"),
                digest_bytes(b"plain\n"),
                6
            ]]))
            .unwrap()
        )
    );

    let current = proof(ARCHIVE_SCHEMA, item).to_value();
    let reread = ArchiveProof::from_value(current.clone()).unwrap();
    assert_eq!(reread.to_value(), current);
    let identity = source_set_digest(ARCHIVE_SCHEMA, &reread.archive_set).unwrap();
    for field in ["original_sha256", "archived_sha256"] {
        let mut tampered = current.clone();
        tampered["archive_set"][0][field] = json!(digest_bytes(b"tampered"));
        let tampered = ArchiveProof::from_value(tampered).unwrap();
        assert_ne!(
            source_set_digest(ARCHIVE_SCHEMA, &tampered.archive_set).unwrap(),
            identity,
            "{field}"
        );
    }
    let refusals: [(&str, Value); 6] = [
        ("class", json!("socket")),
        ("extra", json!(true)),
        ("content", Value::Null),
        ("original_sha256", Value::Null),
        (
            "content",
            json!(r#"{"link_kind":"mount","target":"x","lossy":false}"#),
        ),
        (
            "content",
            json!(r#"{"link_kind":"unix-symlink","target":"x","lossy":false,"data":1}"#),
        ),
    ];
    for (field, value) in refusals {
        let mut refused = current.clone();
        refused["archive_set"][0][field] = value;
        assert!(ArchiveProof::from_value(refused).is_err(), "{field}");
    }
    let mut older = current;
    older["schema_version"] = json!(1);
    assert!(ArchiveProof::from_value(older).is_err());
}
#[test]
fn historical_source_versions() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let git = |args: &[&str]| {
        let output = std::process::Command::new("git")
            .current_dir(&root)
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@example.invalid",
                "-c",
                "core.autocrlf=false",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{args:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    };
    git(&["init", "-q"]);
    let plan = root.join("plan.md");
    let commit = |text: &str| {
        fs::write(&plan, text).unwrap();
        git(&["add", "plan.md"]);
        git(&["commit", "-q", "-m", text.trim()]);
        git(&["rev-parse", "HEAD"])
    };
    commit("older\n");
    let base = commit("base\n");
    commit("middle\n");
    commit("latest\n");
    fs::write(&plan, "working\n").unwrap();

    let collect = |content: Value, git_base: Option<&str>| {
        let mut files = BTreeSet::new();
        let mut historical = HistoricalSources::new();
        let mut missing = BTreeSet::new();
        recorded_source_versions(
            &content,
            &root,
            git_base,
            &mut files,
            &mut historical,
            &mut missing,
            &mut RemovedSources {
                prior: None,
                referenced: BTreeMap::new(),
                origin: None,
            },
        )
        .map(|()| (historical, missing))
    };
    let recorded =
        |text: &str| json!({"source_path":plan,"source_sha256":digest_bytes(text.as_bytes())});
    // Committed versions are rebuilt from the base tree and later commits only.
    for text in ["base\n", "middle\n", "latest\n", "working\n"] {
        let (historical, missing) = collect(recorded(text), Some(&base)).unwrap();
        assert!(missing.is_empty(), "{text}");
        assert_eq!(historical.values().next().unwrap(), text.as_bytes());
    }
    assert_eq!(
        collect(recorded("older\n"), Some(&base)).unwrap().1.len(),
        1
    );
    assert!(collect(recorded("older\n"), None).unwrap().1.is_empty());
    let (_, missing) = collect(recorded("never\n"), None).unwrap();
    assert!(missing
        .iter()
        .next()
        .unwrap()
        .contains(&digest_bytes(b"never\n")));

    let mut snapshot = recorded("never\n");
    snapshot["source_snapshot"] = json!("never\n");
    assert!(collect(snapshot.clone(), None).unwrap().1.is_empty());
    snapshot["source_snapshot"] = json!("tampered\n");
    assert!(collect(snapshot, None)
        .unwrap_err()
        .to_string()
        .contains("snapshot mismatch"));
    let mut bound = recorded("never\n");
    bound["documentation_binding"] = json!({"source_snapshot":"never\n"});
    assert!(collect(bound, None).unwrap().1.is_empty());

    let live = archived_source(SourceClass::Live, &plan, b"working\n").unwrap();
    let earlier = archived_source(SourceClass::Historical, &plan, b"base\n").unwrap();
    let sources = [live, earlier];
    let proof = |schema_version| ArchiveProof {
        schema_version,
        run_id: "run".into(),
        source_worktree: root.clone(),
        boundary: "pipeline-clean".into(),
        plan: plan.clone(),
        scope: "plan".into(),
        source_set_id: String::new(),
        terminal_operation_id: "archive-operation".into(),
        prior_proof: None,
        redaction_rule_version: "archive-redaction-v1".into(),
        redaction_scope: "all".into(),
        closure_markers: BTreeMap::new(),
        archive_set: vec![archived_source(SourceClass::Live, &plan, b"working\n").unwrap()],
        to_delete_set: BTreeSet::new(),
        collector_versions: json!({}),
    };
    let first = &sources[0];
    assert_eq!(
        source_set_digest(1, &sources[..1]).unwrap(),
        digest_bytes(
            &archive_json(&json!([(
                &first.path,
                &first.original_sha256,
                first.original_length
            )]))
            .unwrap()
        )
    );
    assert_ne!(
        source_set_digest(1, &sources[..1]).unwrap(),
        source_set_digest(ARCHIVE_SCHEMA, &sources[..1]).unwrap()
    );
    let mut relabelled =
        vec![archived_source(SourceClass::Historical, &plan, b"working\n").unwrap()];
    assert_ne!(
        source_set_digest(ARCHIVE_SCHEMA, &relabelled).unwrap(),
        source_set_digest(ARCHIVE_SCHEMA, &sources[..1]).unwrap()
    );
    relabelled[0].class = SourceClass::Live;
    relabelled[0].archived_sha256 = None;
    assert_ne!(
        source_set_digest(ARCHIVE_SCHEMA, &relabelled).unwrap(),
        source_set_digest(ARCHIVE_SCHEMA, &sources[..1]).unwrap()
    );

    let old = proof(1).to_value();
    assert!(old["archive_set"][0].get("class").is_none());
    assert_eq!(
        ArchiveProof::from_value(old.clone()).unwrap().to_value(),
        old
    );
    let current = proof(ARCHIVE_SCHEMA).to_value();
    assert_eq!(current["archive_set"][0]["class"], "live");
    assert_eq!(
        ArchiveProof::from_value(current.clone())
            .unwrap()
            .to_value(),
        current
    );
    let mut unknown_class = current.clone();
    unknown_class["archive_set"][0]["class"] = json!("other");
    let mut classless = current.clone();
    classless["archive_set"][0]
        .as_object_mut()
        .unwrap()
        .remove("class");
    let mut old_with_class = old;
    old_with_class["archive_set"][0]["class"] = json!("live");
    let mut future = current;
    future["schema_version"] = json!(ARCHIVE_SCHEMA + 1);
    for refused in [unknown_class, classless, old_with_class, future] {
        assert!(ArchiveProof::from_value(refused).is_err());
    }
}
use super::*;
use pipeline::report::{
    freeze_inputs,
    metrics::{correction_effectiveness, CorrectionEffectiveness},
    FreezeError,
};

thread_local! {
    static CORRECTION_CALCULATION: std::cell::RefCell<Option<(MetricInput, String, CorrectionScope)>> =
        const { std::cell::RefCell::new(None) };
}

pub(super) fn observe_correction_effectiveness(
    input: &MetricInput,
    population: &str,
    scope: CorrectionScope,
) -> Result<CorrectionEffectiveness, FreezeError> {
    CORRECTION_CALCULATION.set(Some((input.clone(), population.into(), scope)));
    correction_effectiveness(input, population, scope)
}

#[test]
fn correction_registration_passes_the_frozen_project_inputs_on_replay() {
    for (reference, expected_ids, status) in [
        ("legacy-event", vec!["root-attempt"], "known"),
        ("late-alias", vec![], "unknown"),
    ] {
        let fixture = tempfile::tempdir().unwrap();
        let worktree = fixture.path().canonicalize().unwrap();
        let common = worktree.join(".git");
        fs::create_dir(&common).unwrap();
        fs::create_dir_all(worktree.join(".dev")).unwrap();
        let register = b"# Mistake Register\n";
        fs::write(worktree.join(".dev/mistake-register.md"), register).unwrap();
        let store = EvidenceStore::open(&common).unwrap();
        let mut original = event(
            "fixture-run",
            "source-op",
            "legacy-event",
            "pipeline",
            "attempt",
            json!({"status":"failed","executor_terminal_state":"failed"}),
        );
        original.attempt_id = Some("root-attempt".into());
        original.recorded_at_unix_ms = 1500;
        store.publish(&original).unwrap();
        let input = correction_input(
            &serde_json::to_vec(&json!({
                "schema_version": 1, "correction_id": "safer-rule", "revision": 1,
                "incident_ids": [reference], "mechanism": null,
                "rule": {"rule_id": "protect-source", "version": "1", "effective_at": 1000,
                    "evidence_refs": [{"evidence_id": original.event_id,
                        "sha256": record_digest(&original).unwrap()}]},
                "verification": {"status": "unknown", "evidence_refs": []},
                "register_sha256": digest_bytes(register)
            }))
            .unwrap(),
        )
        .unwrap();
        let first = register_correction(&common, &worktree, input.clone()).unwrap();
        let first_calculation = CORRECTION_CALCULATION.take().unwrap();
        let operation = first["operation_id"].as_str().unwrap();
        let entry = entry_id(operation).unwrap();
        let correction = store
            .read(&entry, first["record_id"].as_str().unwrap())
            .unwrap();
        let cutoff = correction.recorded_at_unix_ms;
        let path = common
            .join("gal/evidence/v1")
            .join(&entry)
            .join("evidence")
            .join(format!("{}.record.json", correction.event_id));
        let original_bytes = fs::read(&path).unwrap();

        let mut frozen = freeze_inputs(&common, &entry).unwrap();
        assert!(frozen.cutoff_unix_ms >= cutoff);
        frozen.cutoff_unix_ms = cutoff;
        let end_id = format!("{operation}-end");
        frozen.records.retain(|record| record.event_id != end_id);
        frozen
            .scoped_evidence
            .retain(|source| source.event_id != end_id);
        frozen.evidence_ids.remove(&end_id);
        frozen.verify(&common).unwrap();
        let pure_input = MetricInput::from_frozen(&frozen).unwrap();

        let mut late = original.clone();
        late.operation_id = "late-op".into();
        late.event_id = "late-alias".into();
        late.attempt_id = Some("late-attempt".into());
        late.recorded_at_unix_ms = cutoff + 1;
        store.publish(&late).unwrap();
        assert_eq!(store.read(&late.run_id, &late.event_id).unwrap(), late);
        let replay = register_correction(&common, &worktree, input).unwrap();
        let replay_calculation = CORRECTION_CALCULATION.take().unwrap();

        let scoped_digests = |input: &MetricInput| {
            input
                .evidence
                .iter()
                .map(|(source, _)| {
                    (
                        source.scope.clone(),
                        source.event_id.clone(),
                        source.digest.clone(),
                    )
                })
                .collect::<Vec<_>>()
        };
        let project_scope = CorrectionScope::Project;
        let pure_sources = scoped_digests(&pure_input);
        assert_eq!(pure_sources.len(), 3);
        for (actual, population, scope) in [first_calculation, replay_calculation] {
            assert_eq!(population, "actual");
            assert_eq!(scope, project_scope);
            assert_eq!(actual.run_id, pure_input.run_id);
            assert_eq!(actual.cutoff_unix_ms, cutoff);
            assert_eq!(actual.cutoff_unix_ms, pure_input.cutoff_unix_ms);
            assert_eq!(scoped_digests(&actual), pure_sources);
        }
        eprintln!("{reference}: {project_scope:?} at {cutoff}, scoped evidence {pure_sources:?}");

        let report = correction_effectiveness(&pure_input, "actual", project_scope).unwrap();
        let [assessment] = report.corrections.as_slice() else {
            panic!("expected one correction assessment");
        };
        let pure_ids: Vec<_> = assessment
            .canonical_incident_ids
            .iter()
            .map(|incident| incident.incident_id())
            .collect();
        assert_eq!(pure_ids, expected_ids);
        assert_eq!(assessment.confirmed_count, 0);
        if pure_ids.is_empty() {
            let [candidate] = assessment.candidates.as_slice() else {
                panic!("expected one unresolved candidate");
            };
            assert_eq!(candidate.reference, reference);
            assert!(candidate.incident.is_none());
        }
        for cli in [&first, &replay] {
            assert_eq!(cli["association"]["source_association"], status);
            assert_eq!(cli["association"]["source_incident_ids"], json!(pure_ids));
            assert_eq!(
                cli["association"]["recurrence_count"],
                assessment.confirmed_count
            );
        }
        assert_eq!(first, replay);
        assert_eq!(fs::read(path).unwrap(), original_bytes);
    }
}

#[test]
fn finalize_archive_guard_distinguishes_plans_in_the_same_worktree() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    let closures = archive_root(&root).join("closures");
    fs::create_dir_all(&closures).unwrap();
    let marker = closures.join("archived.json");
    fs::write(
        &marker,
        json!({"source_worktree": root, "scope": "previous-plan", "boundary": "pipeline-clean"})
            .to_string(),
    )
    .unwrap();

    assert!(refuse_closed_worktree(&root, &root, Some("next-plan"), None).is_ok());
    assert!(refuse_closed_worktree(&root, &root, Some("previous-plan"), None).is_err());
    assert!(refuse_closed_worktree(&root, &root, None, None).is_ok());

    // A legacy marker without a proof, and a marker without a scope, close everything.
    for legacy in [
        json!({"source_worktree": root, "scope": "previous-plan"}),
        json!({"source_worktree": root}),
        json!({"source_worktree": root, "boundary": "pipeline-clean"}),
    ] {
        fs::write(&marker, legacy.to_string()).unwrap();
        assert!(
            refuse_closed_worktree(&root, &root, Some("next-plan"), None).is_err(),
            "{legacy}"
        );
        assert!(refuse_closed_worktree(&root, &root, None, None).is_err());
    }
}

#[test]
fn closure_boundary_isolation() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    let closures = archive_root(&root).join("closures");
    let proofs = archive_root(&root).join("proofs");
    fs::create_dir_all(&closures).unwrap();
    fs::create_dir_all(&proofs).unwrap();
    let marker = closures.join("archived.json");
    let covers = |scope| refuse_closed_worktree(&root, &root, scope, None).is_err();
    let write_marker = |value: Value| {
        let bytes = value.to_string().into_bytes();
        fs::write(&marker, &bytes).unwrap();
        bytes
    };
    for (boundary, whole) in [
        (json!("pipeline-clean"), false),
        (json!("worktree-remove"), true),
        (json!("unlisted"), true),
        (Value::Null, true),
    ] {
        write_marker(json!({"source_worktree":root,"scope":"first","boundary":boundary}));
        assert!(covers(Some("first")), "{boundary}");
        assert_eq!(covers(Some("second")), whole, "{boundary}");
        assert_eq!(covers(None), whole, "{boundary}");
    }

    let publish = |boundary: &str, run: &str, bytes: &[u8]| {
        let proof = ArchiveProof {
            schema_version: ARCHIVE_SCHEMA,
            run_id: run.into(),
            source_worktree: root.clone(),
            boundary: boundary.into(),
            plan: root.join("first.md"),
            scope: "first".into(),
            source_set_id: source_set_digest(ARCHIVE_SCHEMA, &[]).unwrap(),
            terminal_operation_id: "archive-operation".into(),
            prior_proof: None,
            redaction_rule_version: "archive-redaction-v1".into(),
            redaction_scope: "all".into(),
            closure_markers: BTreeMap::from([(marker.clone(), digest_bytes(bytes))]),
            archive_set: Vec::new(),
            to_delete_set: BTreeSet::new(),
            collector_versions: json!({}),
        };
        let bytes = archive_json(&proof.to_value()).unwrap();
        let path = proofs.join(format!("{}.json", digest_bytes(&bytes)));
        fs::write(&path, bytes).unwrap();
        path
    };
    let legacy = write_marker(json!({"source_worktree":root,"run_id":"run","scope":"first"}));
    assert!(covers(Some("second")));
    // A proof of another root or scope proves nothing either.
    for (field, value) in [
        ("source_worktree", json!(root.join("elsewhere"))),
        ("scope", json!("second")),
    ] {
        let matching = publish("pipeline-clean", "run", &legacy);
        let mut proof: Value = serde_json::from_slice(&fs::read(&matching).unwrap()).unwrap();
        proof[field] = value;
        fs::remove_file(matching).unwrap();
        let bytes = archive_json(&proof).unwrap();
        let other = proofs.join(format!("{}.json", digest_bytes(&bytes)));
        fs::write(&other, bytes).unwrap();
        assert!(covers(Some("second")), "{field}");
        fs::remove_file(other).unwrap();
    }
    // A proof of another run or another marker generation proves nothing.
    publish("pipeline-clean", "other-run", &legacy);
    let earlier = publish("pipeline-clean", "run", b"earlier generation");
    assert!(covers(Some("second")));
    fs::remove_file(earlier).unwrap();
    let proof = publish("pipeline-clean", "run", &legacy);
    assert!(!covers(Some("second")));
    assert!(!covers(None));
    assert!(covers(Some("first")));
    // A revoked proof proves nothing.
    let revoked = archive_root(&root).join("revoked");
    fs::create_dir_all(&revoked).unwrap();
    let withdrawn = revoked.join(proof.file_name().unwrap());
    fs::write(&withdrawn, "{}").unwrap();
    assert!(covers(Some("second")));
    fs::remove_file(withdrawn).unwrap();
    // Any second matching proof is ambiguous, including an earlier whole-worktree archive
    // whose marker a later archive overwrote. A changed proof is not verifiable.
    for bytes in [legacy.as_slice(), b"overwritten marker"] {
        let second = publish("worktree-remove", "run", bytes);
        assert!(covers(Some("second")));
        assert!(covers(None));
        fs::remove_file(second).unwrap();
    }
    fs::write(&proof, "changed").unwrap();
    assert!(covers(Some("second")));
    assert_eq!(fs::read(&marker).unwrap(), legacy);

    // An operation without a run belongs to a scope only through a receipt in that scope.
    let record = |kind: &str, content: Value| {
        event(
            "entry-unbound",
            "op-unbound",
            kind,
            "planning",
            kind,
            content,
        )
    };
    let mut records = vec![record("operation-begin", json!({}))];
    let claim = |records: &[EvidenceRecord], scope| {
        unbound_operation_receipt_claim(records, "op-unbound", &root, scope)
    };
    assert_eq!(claim(&records, "first"), None);
    fs::create_dir_all(root.join(dispatch::dispatch::PIPELINE_ROOT)).unwrap();
    records.push(record(
            "gate-result",
            json!({"receipt_path":format!("{}/first/gate.receipt.md", dispatch::dispatch::PIPELINE_ROOT)}),
        ));
    assert_eq!(claim(&records, "first"), Some(true));
    assert_eq!(claim(&records, "second"), Some(false));
}
#[test]
fn run_association_recovers_and_rejects_conflicts() {
    let root = tempfile::tempdir().unwrap();
    let scope = root.path().join("scope");
    fs::create_dir_all(&scope).unwrap();
    let receipt = scope.join("preflight.receipt.md");
    fs::write(&receipt, "overall: fail\n").unwrap();
    assert_eq!(resolve_run(root.path(), &receipt), RunAssociation::None);
    associate_run(root.path(), &receipt, "run-one", "op-one").unwrap();
    assert_eq!(
        resolve_run(root.path(), &receipt),
        RunAssociation::Bound("run-one".into())
    );
    fs::write(&receipt, "run_id: run-two\n").unwrap();
    assert_eq!(resolve_run(root.path(), &receipt), RunAssociation::Unknown);
    fs::write(&receipt, "run_id: run-one\n").unwrap();
    fs::write(
        scope.join("coordinator.json"),
        r#"{"accounting_run":{"run_id":"run-one"}}"#,
    )
    .unwrap();
    assert_eq!(
        resolve_run(root.path(), &receipt),
        RunAssociation::Bound("run-one".into())
    );
    fs::write(
        scope.join("coordinator.json"),
        r#"{"accounting_run":{"run_id":"run-two"}}"#,
    )
    .unwrap();
    assert_eq!(resolve_run(root.path(), &receipt), RunAssociation::Unknown);

    // The same run associates again without a new generation.
    associate_run(root.path(), &receipt, "run-one", "op-repeat").unwrap();
    let store = EvidenceStore::open(root.path()).unwrap();
    assert_eq!(run_generations(&store, &receipt).unwrap().len(), 1);
    // A different run is stored as the next generation.
    associate_run(root.path(), &receipt, "run-two", "op-two").unwrap();
    assert_eq!(run_generations(&store, &receipt).unwrap().len(), 2);
    fs::write(&receipt, "run_id: run-two\n").unwrap();
    assert_eq!(
        resolve_run(root.path(), &receipt),
        RunAssociation::Bound("run-two".into())
    );
}

#[test]
fn report_generation_resolves_each_run_by_exact_identity() {
    let root = tempfile::tempdir().unwrap();
    let scope = root.path().join("scope");
    fs::create_dir_all(&scope).unwrap();
    let receipt = scope.join("preflight.receipt.md");
    let store = EvidenceStore::open(root.path()).unwrap();
    let find = |run: &str| lookup_run_generation(root.path(), &receipt, run).unwrap();
    assert_eq!(find("run-one"), None);

    // An association written by an earlier binary is the first generation.
    let legacy = event(
        &scope_entry(&receipt),
        "op-one",
        "run-association",
        "pipeline",
        "run-association",
        json!({"run_id":"run-one"}),
    );
    store.publish(&legacy).unwrap();
    assert_eq!(
        resolve_run(root.path(), &receipt),
        RunAssociation::Bound("run-one".into())
    );

    associate_run(root.path(), &receipt, "run-two", "op-two").unwrap();
    assert_eq!(
        resolve_run(root.path(), &receipt),
        RunAssociation::Bound("run-two".into())
    );
    assert_eq!(find("run-one"), Some(legacy.clone()));
    let second = find("run-two").unwrap();
    assert_eq!(second.operation_id, "op-two");
    assert_eq!(find("run-three"), None);

    // Associating an earlier run again neither rewrites it nor makes it current.
    associate_run(root.path(), &receipt, "run-one", "op-late").unwrap();
    assert_eq!(run_generations(&store, &receipt).unwrap(), [legacy, second]);
    assert_eq!(
        resolve_run(root.path(), &receipt),
        RunAssociation::Bound("run-two".into())
    );
}

#[test]
fn report_generation_import_lists_unowned_markers_as_gaps() {
    let root = tempfile::tempdir().unwrap();
    let common = root.path().join("common");
    fs::create_dir_all(&common).unwrap();
    let store = EvidenceStore::open(&common).unwrap();
    let markers = root.path().join(".dev/pipeline/usage-gap");
    fs::create_dir_all(&markers).unwrap();
    let write = |name: &str, body: &str| {
        let path = markers.join(name);
        fs::write(&path, body).unwrap();
        path
    };
    let current = write("a.json", r#"{"invocation_id":"current","reason":"x"}"#);
    let first = write("b.json", r#"{"invocation_id":"first","reason":"y"}"#);
    let foreign = write("c.json", r#"{"invocation_id":"foreign","reason":"z"}"#);
    let unnamed = write("d.json", r#"{"reason":"unnamed"}"#);
    let broken = write("e.json", "not json");
    let unowned = [foreign, unnamed, broken];
    let kept: Vec<_> = unowned.iter().map(|path| fs::read(path).unwrap()).collect();
    let input = BeginInput {
        phase: "pipeline".into(),
        invocation_id: "current".into(),
        run_id: None,
        worktree: root.path().to_path_buf(),
        host: "gal".into(),
        host_session: None,
        owner_pid: None,
        plan_scope: None,
    };
    let begin_content = json!({"invocation_id":"first"});
    let gaps = import_markers(&store, "entry-one", "op-one", &input, &begin_content).unwrap();
    assert_eq!(gaps, unowned);
    assert!(!current.exists());
    assert!(!first.exists());
    let after: Vec<_> = gaps.iter().map(|path| fs::read(path).unwrap()).collect();
    assert_eq!(after, kept);
    let mut imported: Vec<_> = entries(&store, "entry-one")
        .unwrap()
        .into_iter()
        .map(|record| record.content["invocation_id"].as_str().unwrap().to_owned())
        .collect();
    imported.sort();
    assert_eq!(imported, ["current", "first"]);
}

#[test]
fn receipt_only_run_is_recovered_and_coordinator_only_is_unknown() {
    let root = tempfile::tempdir().unwrap();
    let scope = root.path().join("scope");
    fs::create_dir_all(&scope).unwrap();
    let receipt = scope.join("preflight.receipt.md");
    fs::write(&receipt, "run_id: run-one\n").unwrap();
    assert_eq!(
        resolve_run(root.path(), &receipt),
        RunAssociation::Bound("run-one".into())
    );
    fs::write(&receipt, "overall: fail\n").unwrap();
    fs::write(
        scope.join("coordinator.json"),
        r#"{"accounting_run":{"run_id":"run-one"}}"#,
    )
    .unwrap();
    assert_eq!(resolve_run(root.path(), &receipt), RunAssociation::Unknown);
}

#[test]
fn receipt_freshness_preserves_unknown_for_unparseable_fields() {
    for (text, actual, reason) in [
        ("", json!({}), "receipt-has-no-expiration"),
        ("expires_at: invalid\n", json!({}), "unparseable-expiration"),
        (
            "expires_at: 1\nexpires_at: 2\n",
            json!({}),
            "duplicate-receipt-field",
        ),
        (
            "expires_at: 1\n",
            Value::Null,
            "receipt-envelope-unavailable",
        ),
    ] {
        let facts = receipt_freshness(text, &Value::Null, &actual);
        assert_eq!(facts["expiration"]["status"], "unknown");
        assert_eq!(facts["expiration"]["reason"], reason);
    }
    let facts = receipt_freshness(
        "overall: pass\noverall: fail\nprompt_sha256: a\nprompt_sha256: b\n",
        &Value::Null,
        &json!({}),
    );
    for condition in ["prompt_sha256", "receipt_verdict"] {
        assert_eq!(facts[condition]["status"], "unknown");
        assert_eq!(facts[condition]["reason"], "duplicate-receipt-field");
    }
    assert_eq!(
        facts["prompt_sha256"]["observed_fields"]["prompt_sha256"],
        json!(["a", "b"])
    );
}

#[test]
fn report_entry_parent_refuses_closed_bound_and_foreign_chains() {
    let repo = tempfile::tempdir().unwrap();
    let root = repo.path().canonicalize().unwrap();
    assert!(std::process::Command::new("git")
        .current_dir(&root)
        .args(["init", "-q"])
        .status()
        .unwrap()
        .success());
    let common = root.join(".git");
    let prompt = root.join(".dev/plans/entry.prompt.md");
    fs::create_dir_all(prompt.parent().unwrap()).unwrap();
    fs::write(&prompt, "# Entry\n").unwrap();
    let attempt = |parent: Option<&str>, exit: gal_engine::ExitCode, bind: Option<&str>| {
        let mut observation = PipelineObservation::start(&root, &prompt, json!({})).unwrap();
        if let Some(run) = bind {
            observation
                .pipeline_operation(run, &root, None, None)
                .unwrap();
        }
        observation.finish_entry(
            exit,
            json!({}),
            EntryNote {
                kind: "preflight",
                prompt_sha256: digest_bytes(b"# Entry\n"),
                root: parent.map(str::to_owned),
                evidence: Value::Null,
            },
        )
    };
    let refused = gal_engine::ExitCode::Error;
    let passed = gal_engine::ExitCode::Success;
    let first = attempt(None, refused, None).unwrap();
    let scope = crate::commands::run_state::plan_input::resolve_scope(&prompt).unwrap();
    let parent = |id: &str, scope: &str| {
        check_entry_parent(&common, &root, scope, id).map_err(|error| error.0)
    };
    parent(&first, &scope).unwrap();
    let second = attempt(Some(&first), refused, None).unwrap();
    for (id, why) in [
        (second.as_str(), "is not the root"),
        ("op-UNKNOWN", "is not an operation id"),
        ("op-0000000000000000", "has no recorded preflight entry"),
    ] {
        assert!(parent(id, &scope).unwrap_err().contains(why), "{id}");
    }
    assert!(parent(&first, "other").unwrap_err().contains("another"));
    let unbound_pass = attempt(None, passed, None).unwrap();
    assert!(parent(&unbound_pass, &scope)
        .unwrap_err()
        .contains("is not a refusal"));

    let closed = attempt(None, refused, None).unwrap();
    EvidenceStore::open(&common)
        .unwrap()
        .publish(&event(
            &entry_id(&closed).unwrap(),
            &closed,
            TERMINAL_EVENT,
            "pipeline",
            TERMINAL_EVENT,
            json!({}),
        ))
        .unwrap();
    assert!(parent(&closed, &scope).unwrap_err().contains("is closed"));
    assert!(attempt(Some(&closed), refused, None).is_err());

    let repair = attempt(Some(&first), passed, Some("run-entry")).unwrap();
    let chain = EvidenceStore::open(&common)
        .unwrap()
        .read("run-entry", &format!("{first}-entry-chain"))
        .unwrap();
    assert_eq!(chain.content["members"], json!([first, second, repair]));
    assert!(parent(&first, &scope)
        .unwrap_err()
        .contains("already bound"));
    assert!(attempt(Some(&first), refused, None).is_err());
}

/// A committed worktree with one associated run and standalone receipts for it.
struct TerminalFixture {
    _repo: tempfile::TempDir,
    root: PathBuf,
    common: PathBuf,
    prompt: PathBuf,
    scope: PathBuf,
    executable: String,
    head: String,
}

impl TerminalFixture {
    fn committed_run() -> Self {
        let repo = tempfile::tempdir().unwrap();
        let root = repo.path().canonicalize().unwrap();
        let git = |args: &[&str]| {
            let output = std::process::Command::new("git")
                .current_dir(&root)
                .args([
                    "-c",
                    "user.name=fixture",
                    "-c",
                    "user.email=fixture@example.test",
                ])
                .args(args)
                .output()
                .unwrap();
            assert!(output.status.success(), "{args:?}");
            String::from_utf8(output.stdout).unwrap().trim().to_owned()
        };
        git(&["init", "-q"]);
        git(&["commit", "-q", "--allow-empty", "-m", "fixture"]);
        let head = git(&["rev-parse", "HEAD"]);
        let prompt = root.join(".dev/plans/capture.prompt.md");
        let scope = root.join(".dev/pipeline/capture");
        fs::create_dir_all(prompt.parent().unwrap()).unwrap();
        fs::create_dir_all(&scope).unwrap();
        fs::write(&prompt, "# Capture\n").unwrap();
        let executable = root.join("fixture-executable");
        fs::write(&executable, "fixture executable").unwrap();
        let fixture = Self {
            common: root.join(".git"),
            executable: super::super::pipeline_execution::binding_path_text(&executable),
            _repo: repo,
            root,
            prompt,
            scope,
            head,
        };
        fixture.write_terminal_receipt(
            "preflight.receipt.md",
            "standalone",
            "run_id: run-one\nAuthorization: Bearer fixture-credential\n",
        );
        fixture.write_terminal_receipt(
            "pipeline-handback-check.receipt.md",
            "standalone",
            &format!("decision: goal-verified\nhead: {}\n", fixture.head),
        );
        associate_run(
            &fixture.common,
            &fixture.scope.join("preflight.receipt.md"),
            "run-one",
            "op-one",
        )
        .unwrap();
        fixture
    }

    fn terminal_binding(&self, binding_scope: &str) -> pipeline::coordinator::ExecutionBinding {
        pipeline::coordinator::ExecutionBinding {
            version: pipeline::coordinator::ExecutionBinding::VERSION,
            binding_scope: binding_scope.into(),
            worktree_root: super::super::pipeline_execution::binding_path_text(&self.root),
            executable_path: self.executable.clone(),
            executable_sha256: digest_bytes(&fs::read(&self.executable).unwrap()),
        }
    }

    fn write_terminal_receipt(&self, name: &str, binding_scope: &str, body: &str) {
        let binding = self.terminal_binding(binding_scope);
        let coordinator = binding_scope.strip_prefix("coordinator:").map(|plan| {
            let path = self.scope.join("coordinator.json").canonicalize().unwrap();
            format!(
                "plan_scope: {plan}\ncoordinator_path: {}\n",
                path.to_string_lossy().replace('\\', "/")
            )
        });
        fs::write(
                self.scope.join(name),
                format!(
                    "binding_scope: {binding_scope}\nexecution_binding_sha256: {}\nexecutable_path: {}\nexecutable_sha256: {}\n{}{body}",
                    binding.digest().unwrap(),
                    binding.executable_path,
                    binding.executable_sha256,
                    coordinator.unwrap_or_default(),
                ),
            )
            .unwrap();
    }

    fn state_bytes(run: &str) -> Vec<u8> {
        serde_json::to_vec(&json!({"accounting_run":{"run_id":run}})).unwrap()
    }

    fn end_run(&self, outcome: &str) -> Result<Value, CaptureError> {
        record_pipeline_terminal(&self.root, &self.prompt, "run-one", outcome)
    }

    fn is_retired(&self) -> bool {
        refuse_retired_run(&self.common, "run-one").is_err()
    }
}

#[test]
fn report_terminal_handoff_binds_original_and_redacted_receipts() {
    let fixture = TerminalFixture::committed_run();
    let mut state =
        pipeline::coordinator::CoordinatorState::new_legacy("capture", "prompt", "task", "test");
    state.profile = pipeline::coordinator::ContinuationProfile::CodexStopV1;
    state.activation_digest = Some("activation".into());
    state.execution_binding = Some(fixture.terminal_binding("coordinator:capture"));
    let coordinator = fixture.scope.join("coordinator.json");
    let coordinator_bytes = serde_json::to_vec(&state).unwrap();
    fs::write(&coordinator, &coordinator_bytes).unwrap();
    let handback = |head: &str, revision: u64| {
        fixture.write_terminal_receipt(
                "pipeline-handback-check.receipt.md",
                "coordinator:capture",
                &format!(
                    "decision: goal-verified\nhead: {head}\ncoordinator_revision: {revision}\ncoordinator_commit: none\n"
                ),
            )
    };
    let refused = |reason: &str| {
        let error = fixture.end_run("goal-verified").unwrap_err().to_string();
        assert!(error.contains(reason), "{error}");
        assert!(!fixture.is_retired());
        assert!(!archive_root(&fixture.common).join("closures").exists());
    };

    // A guarded run never accepts a standalone handback receipt.
    refused("guarded run needs a coordinator receipt");
    handback("0000000", state.revision);
    refused("handback receipt commit mismatch");
    handback(&fixture.head, state.revision + 1);
    refused("handback receipt coordinator mismatch");
    handback(&fixture.head, state.revision);
    fs::write(&fixture.executable, "rebuilt executable").unwrap();
    refused("receipt execution binding mismatch");
    fs::write(&fixture.executable, "fixture executable").unwrap();

    let preflight = fs::read(fixture.scope.join("preflight.receipt.md")).unwrap();
    let record = fixture.end_run("goal-verified").unwrap();
    assert_eq!(record["end_unix_ms"], record["cutoff_unix_ms"]);
    let handoff = &record["handoff"];
    assert_eq!(handoff["binding_scope"], "coordinator:capture");
    assert_eq!(handoff["coordinator_revision"], state.revision);
    assert_eq!(
        handoff["coordinator"]["original_sha256"],
        digest_bytes(&coordinator_bytes)
    );
    assert_eq!(
        handoff["preflight"]["original_sha256"],
        digest_bytes(&preflight)
    );
    let redacted = handoff["preflight"]["redacted"].as_str().unwrap();
    assert!(!redacted.contains("fixture-credential"), "{redacted}");
    assert_eq!(
        handoff["preflight"]["redacted_sha256"],
        digest_bytes(redacted.as_bytes())
    );
    assert_ne!(
        handoff["preflight"]["redacted_sha256"],
        handoff["preflight"]["original_sha256"]
    );
    assert!(!record.to_string().contains("fixture-credential"));
    assert_eq!(fs::read(&coordinator).unwrap(), coordinator_bytes);
}

#[test]
fn report_terminal_record_closes_only_its_run() {
    use super::super::report_capture::atomic_write;
    let fixture = TerminalFixture::committed_run();
    let receipt = fixture.scope.join("preflight.receipt.md");
    let coordinator = fixture.scope.join("coordinator.json");
    let documentation = fixture.scope.join("documentation-state.json");
    let retired = TerminalFixture::state_bytes("run-one");
    atomic_write(&coordinator, &retired).unwrap();

    let record = fixture.end_run("design-defect").unwrap();
    assert!(record["handoff"].is_null());
    assert_eq!(fixture.end_run("design-defect").unwrap(), record);
    assert!(fixture.end_run("goal-verified").is_err());

    assert_eq!(resolve_run(&fixture.common, &receipt), RunAssociation::None);
    assert!(associate_run(&fixture.common, &receipt, "run-one", "op-late").is_err());
    let begin_run = |run: &str, invocation: &str| {
        begin(
            &fixture.common,
            BeginInput {
                phase: "pipeline".into(),
                invocation_id: invocation.into(),
                run_id: Some(run.into()),
                worktree: fixture.root.clone(),
                host: "gal".into(),
                host_session: None,
                owner_pid: None,
                plan_scope: Some("capture".into()),
            },
        )
    };
    assert!(begin_run("run-one", "retired").is_err());

    let changed =
        serde_json::to_vec(&json!({"accounting_run":{"run_id":"run-one"},"revision":9})).unwrap();
    assert!(atomic_write(&coordinator, &changed).is_err());
    assert!(write_documentation_state(&documentation, b"{}", "run-one").is_err());
    assert!(recover_run_journal(&fixture.scope.join("projection-journal.json")).is_err());
    assert_eq!(fs::read(&coordinator).unwrap(), retired);
    assert!(!documentation.exists());

    let covers =
        |run| refuse_closed_worktree(&fixture.common, &fixture.root, Some("capture"), run).is_err();
    assert!(covers(Some("run-one")));
    assert!(!covers(Some("run-two")));
    assert!(!covers(None));
    let closures = archive_root(&fixture.common.canonicalize().unwrap()).join("closures");
    let finalize = closures.join(format!(
        "{}.json",
        digest_bytes(&archive_json(&json!([fixture.root, "run-one", "capture"])).unwrap())
    ));
    assert_eq!(fs::read_dir(&closures).unwrap().count(), 1);
    assert!(!finalize.exists());
    assert_eq!(
        closure_boundary_to_record(&fixture.common, &finalize, "pipeline-clean").unwrap(),
        "pipeline-clean"
    );

    // A new run takes the next generation while the old files are still in place.
    begin_run("run-two", "next").unwrap();
    associate_run(&fixture.common, &receipt, "run-two", "op-two").unwrap();
    assert_eq!(
        resolve_run(&fixture.common, &receipt),
        RunAssociation::Bound("run-two".into())
    );
    atomic_write(&coordinator, &TerminalFixture::state_bytes("run-two")).unwrap();
    EvidenceStore::open(&fixture.common)
        .unwrap()
        .publish(&event(
            "run-one",
            "op-late",
            "late-event",
            "gate",
            "gate-result",
            json!({"late":true}),
        ))
        .unwrap();
}

#[test]
fn report_terminal_contention_refuses_without_deadlock() {
    let fixture = TerminalFixture::committed_run();
    let revision = fixture.scope.join(".coordinator-revision-lock");
    fs::create_dir(&revision).unwrap();
    let error = fixture.end_run("design-defect").unwrap_err().to_string();
    assert!(
        error.contains("coordinator revision lock unavailable"),
        "{error}"
    );
    assert!(!fixture.is_retired());
    fs::remove_dir(&revision).unwrap();

    let held = lock(&fixture.common).unwrap();
    let (sender, receiver) = std::sync::mpsc::channel();
    let (root, prompt) = (fixture.root.clone(), fixture.prompt.clone());
    let writer = std::thread::spawn(move || {
        let recorded = record_pipeline_terminal(&root, &prompt, "run-one", "design-defect");
        sender.send(recorded.is_ok()).unwrap();
    });
    assert!(receiver
        .recv_timeout(std::time::Duration::from_millis(500))
        .is_err());
    drop(held);
    assert!(receiver
        .recv_timeout(std::time::Duration::from_secs(60))
        .unwrap());
    writer.join().unwrap();
}

thread_local! {
    static ARCHIVE_WRITE_HOOK: std::cell::RefCell<Option<Box<dyn FnOnce(&Path)>>> =
        const { std::cell::RefCell::new(None) };
}

pub(super) fn run_archive_write_hook(path: &Path) {
    if let Some(hook) = ARCHIVE_WRITE_HOOK.with(|hook| hook.borrow_mut().take()) {
        hook(path);
    }
}

thread_local! {
    static ARCHIVE_SELECT_HOOK: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
}

pub(super) fn run_archive_select_hook() {
    if let Some(hook) = ARCHIVE_SELECT_HOOK.with(|hook| hook.borrow_mut().take()) {
        hook();
    }
}

pub(super) struct ZipFixture {
    _repo: tempfile::TempDir,
    pub(super) root: PathBuf,
    pub(super) common: PathBuf,
    base: String,
}

impl ZipFixture {
    pub(super) const PLAN: &'static str = "# Zip\ncommitted plan body\n";

    pub(super) fn committed_zip_fixture() -> Self {
        Self::with_init(&[])
    }

    fn with_init(options: &[&str]) -> Self {
        let repo = tempfile::tempdir().unwrap();
        let base_dir = repo.path().canonicalize().unwrap();
        let root = base_dir.join("main");
        fs::create_dir_all(&root).unwrap();
        let mut init = vec!["init", "-q", "-b", "main"];
        init.extend_from_slice(options);
        zip_git(&root, &init);
        zip_git(&root, &["config", "core.autocrlf", "false"]);
        fs::write(
            root.join(".gitignore"),
            ".dev/pipeline/\n.dev/reports/\n.dev/out/\n",
        )
        .unwrap();
        fs::create_dir_all(root.join(".dev/plans")).unwrap();
        fs::write(root.join(".dev/plans/zip.prompt.md"), Self::PLAN).unwrap();
        zip_git(&root, &["add", "-A"]);
        zip_git(&root, &["commit", "-q", "-m", "plan"]);
        let base = zip_git(&root, &["rev-parse", "HEAD"]);
        let common = pipeline::support::git_dir::git_common_dir_in(&root)
            .unwrap()
            .canonicalize()
            .unwrap();
        Self {
            _repo: repo,
            root,
            common,
            base,
        }
    }

    fn publish_zip_record(&self, record: &EvidenceRecord) {
        EvidenceStore::open(&self.common)
            .unwrap()
            .publish(record)
            .unwrap();
    }

    /// Associates a run at `root` and records its plan and prompt version.
    pub(super) fn start_zip_run(&self, root: &Path, run: &str, extra: Value) {
        let receipt = root.join(".dev/pipeline/zip/preflight.receipt.md");
        fs::create_dir_all(receipt.parent().unwrap()).unwrap();
        fs::write(&receipt, format!("run_id: {run}\n")).unwrap();
        associate_run(&self.common, &receipt, run, "op-0000000000000001").unwrap();
        let prompt = fs::read(root.join(".dev/plans/zip.prompt.md")).unwrap();
        let mut content = json!({"run_id":run,"git_base":self.base,
                "prompt_path":".dev/plans/zip.prompt.md","prompt_sha256":digest_bytes(&prompt)});
        if let (Some(content), Some(extra)) = (content.as_object_mut(), extra.as_object()) {
            content.extend(extra.clone());
        }
        self.publish_zip_record(&event(
            run,
            "op-0000000000000001",
            "run",
            "pipeline",
            "run",
            content,
        ));
    }

    pub(super) fn record_zip_attempt(
        &self,
        run: &str,
        event_id: &str,
        attempt: &str,
        content: Value,
    ) {
        let mut record = event(
            run,
            "op-0000000000000002",
            event_id,
            "test",
            "gate-result",
            content,
        );
        record.task_id = Some(format!("T-{:02}", 1));
        record.attempt_id = Some(attempt.into());
        self.publish_zip_record(&record);
        std::thread::sleep(std::time::Duration::from_millis(3));
    }

    fn record_zip_usage(&self, run: &str, snapshot: &str, attempt: &str, cutoff: u64) {
        let mut observation = dispatch::usage::UsageObservation::new();
        observation.identity.attempt_id = Some(attempt.into());
        pipeline::usage::UsageStore::open(&self.common)
            .unwrap()
            .publish(&pipeline::usage::SnapshotEvidence {
                schema_version: 1,
                snapshot_id: snapshot.into(),
                run_id: run.into(),
                cutoff_unix_ms: cutoff,
                observations: vec![pipeline::usage::ObservationRecord {
                    observation_id: snapshot.into(),
                    observation,
                }],
                intervals: vec![],
            })
            .unwrap();
    }

    pub(super) fn end_zip_run(&self, root: &Path, run: &str) -> Value {
        record_pipeline_terminal(
            root,
            &root.join(".dev/plans/zip.prompt.md"),
            run,
            "design-defect",
        )
        .unwrap()
    }

    pub(super) fn assemble_zip(&self, root: &Path, run: &str) -> Result<RunArchive, CaptureError> {
        assemble_run_archive(root, &ArchiveIdentity::Run(run.into()))
    }

    fn evidences(&self) -> Vec<String> {
        let Ok(listing) = fs::read_dir(self.root.join(".dev/reports/evidences")) else {
            return Vec::new();
        };
        let mut names: Vec<_> = listing
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }
}

fn zip_git(root: &Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .current_dir(root)
        .args([
            "-c",
            "user.name=fixture",
            "-c",
            "user.email=fixture@example.test",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

fn zip_entries(archive: &RunArchive) -> BTreeMap<String, String> {
    use std::io::Read;
    let mut reader = zip::ZipArchive::new(fs::File::open(&archive.path).unwrap()).unwrap();
    (0..reader.len())
        .map(|index| {
            let mut file = reader.by_index(index).unwrap();
            let name = file.name().unwrap().into_owned();
            let mut text = String::new();
            file.read_to_string(&mut text).unwrap();
            (name, text)
        })
        .collect()
}

fn zip_manifest(entries: &BTreeMap<String, String>) -> Value {
    serde_json::from_str(&entries["manifest.json"]).unwrap()
}

#[test]
fn report_zip_keeps_both_attempts_in_order_with_missing_usage() {
    let fixture = ZipFixture::committed_zip_fixture();
    fixture.start_zip_run(&fixture.root, "run-zip", json!({}));
    fixture.record_zip_attempt(
        "run-zip",
        "test-first",
        "test-1",
        json!({"outcome":"fail","exit_status":1,"output":"first test output"}),
    );
    fixture.record_zip_attempt(
        "run-zip",
        "test-second",
        "test-2",
        json!({"outcome":"pass","exit_status":0,"output":"second test output"}),
    );
    fixture.record_zip_usage("run-zip", "usage-second", "test-2", 1);
    fixture.end_zip_run(&fixture.root, "run-zip");

    let archive = fixture.assemble_zip(&fixture.root, "run-zip").unwrap();
    let entries = zip_entries(&archive);
    let summary = &entries["summary.md"];
    let first = summary.find("records/run-zip/test-first.json").unwrap();
    let second = summary.find("records/run-zip/test-second.json").unwrap();
    assert!(first < second, "{summary}");
    assert!(summary.contains("| test-1 | not provided |"), "{summary}");
    assert!(
        summary.contains("| test-2 | 1 observation(s) |"),
        "{summary}"
    );
    assert!(entries["records/run-zip/test-first.json"].contains("first test output"));
    assert!(entries["records/run-zip/test-second.json"].contains("second test output"));
    assert!(entries.contains_key("usage/evidence/usage-second.json"));
    assert!(entries.contains_key("records/run-zip/pipeline-terminal.json"));
    for link in summary.split("](").skip(1) {
        let target = link.split(')').next().unwrap();
        assert!(entries.contains_key(target), "{target}");
    }
    let verified =
        verify_run_archive(&fixture.root, &ArchiveIdentity::Run("run-zip".into())).unwrap();
    assert_eq!(verified.sha256, archive.sha256);
}

#[test]
fn report_zip_stores_only_content_that_git_does_not_keep() {
    let fixture = ZipFixture::committed_zip_fixture();
    let root = &fixture.root;
    let scope = root.join(".dev/pipeline/zip");
    let output = root.join(".dev/out/shared.log");
    fs::create_dir_all(output.parent().unwrap()).unwrap();
    fs::write(&output, "unique shared output\n").unwrap();
    fs::write(root.join(".dev/out/unrelated.log"), "unrelated output\n").unwrap();
    let task_log = format!("T-{:02}/executor.log", 1);
    for (path, body) in [
        ("nested/.git/config", "nested checkout"),
        ("nested/file.txt", "nested checkout file"),
        ("cache/blob.txt", "cached bytes"),
        ("target/build.txt", "build bytes"),
        ("test-evidence/v1/index.json", "evidence index"),
        (task_log.as_str(), "executor log"),
        (".operation-custody", "lock node"),
    ] {
        let path = scope.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    }
    let recorded = "# Zip\nembedded snapshot that no commit holds\n";
    fixture.start_zip_run(
        root,
        "run-zip",
        json!({"source_path":".dev/plans/zip.prompt.md",
                "source_sha256":digest_bytes(recorded.as_bytes()),"source_snapshot":recorded}),
    );
    for id in ["first-output", "second-output"] {
        fixture.record_zip_attempt("run-zip", id, id, json!({"stdout_path":output}));
    }
    zip_git(root, &["checkout", "-q", "-b", "topic"]);
    fs::write(root.join("code.txt"), "merged code\n").unwrap();
    zip_git(root, &["add", "code.txt"]);
    zip_git(root, &["commit", "-q", "-m", "code"]);
    zip_git(root, &["checkout", "-q", "main"]);
    zip_git(root, &["merge", "-q", "topic"]);
    fixture.end_zip_run(root, "run-zip");

    let entries = zip_entries(&fixture.assemble_zip(root, "run-zip").unwrap());
    let manifest = zip_manifest(&entries);
    assert!(manifest["code"]["final_reachable_from"].is_string());
    assert!(!entries.contains_key("git/changes.diff"));
    let all = entries.values().cloned().collect::<Vec<_>>().join("\n");
    for absent in [
        "committed plan body",
        "merged code",
        "nested checkout",
        "cached bytes",
        "build bytes",
        "evidence index",
        "lock node",
        "unrelated output",
    ] {
        assert!(!all.contains(absent), "{absent}");
    }
    let holding = |text: &str| {
        entries
            .iter()
            .filter(|(name, body)| *name != "manifest.json" && body.contains(text))
            .count()
    };
    assert!(!entries["manifest.json"].contains("recipe"));
    assert_eq!(holding("unique shared output"), 1);
    assert_eq!(holding("executor log"), 1);
    assert_eq!(holding("embedded snapshot that no commit holds"), 1);
    let versions = manifest["versions"].as_array().unwrap();
    let committed = digest_bytes(ZipFixture::PLAN.as_bytes());
    let reference = versions
        .iter()
        .find(|version| version["sha256"] == committed.as_str())
        .unwrap();
    assert!(reference["commit"].is_string() && reference["blob"].is_string());
    assert!(reference.get("stored").is_none());
}

#[test]
fn report_zip_keeps_bodies_and_diff_of_an_unreachable_run() {
    let fixture = ZipFixture::committed_zip_fixture();
    let root = &fixture.root;
    zip_git(root, &["checkout", "-q", "-b", "topic"]);
    fs::write(
        root.join(".dev/plans/zip.prompt.md"),
        "# Zip\nbranch only prompt\n",
    )
    .unwrap();
    fs::write(root.join("code.txt"), "branch only code\n").unwrap();
    zip_git(root, &["add", "-A"]);
    zip_git(root, &["commit", "-q", "-m", "branch"]);
    fixture.start_zip_run(root, "run-zip", json!({}));
    zip_git(root, &["checkout", "-q", "--detach"]);
    zip_git(root, &["branch", "-q", "-D", "topic"]);
    fixture.end_zip_run(root, "run-zip");

    let entries = zip_entries(&fixture.assemble_zip(root, "run-zip").unwrap());
    let manifest = zip_manifest(&entries);
    assert!(manifest["code"]["final_reachable_from"].is_null());
    assert!(entries["git/changes.diff"].contains("+branch only code"));
    let stored = manifest["versions"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|version| version["stored"].as_str())
        .collect::<Vec<_>>();
    assert_eq!(stored.len(), 1, "{manifest}");
    assert!(entries[stored[0]].contains("branch only prompt"));
}

#[test]
fn report_zip_keeps_the_code_of_a_run_whose_branch_still_exists() {
    let fixture = ZipFixture::committed_zip_fixture();
    let root = &fixture.root;
    zip_git(root, &["checkout", "-q", "-b", "topic"]);
    fs::write(
        root.join(".dev/plans/zip.prompt.md"),
        "# Zip\nbranch only prompt\n",
    )
    .unwrap();
    fs::write(root.join("code.txt"), "branch only code\n").unwrap();
    zip_git(root, &["add", "-A"]);
    zip_git(root, &["commit", "-q", "-m", "branch"]);
    fixture.start_zip_run(root, "run-zip", json!({}));
    fixture.end_zip_run(root, "run-zip");

    // The run's own branch is still there, yet it can disappear after the archive.
    let entries = zip_entries(&fixture.assemble_zip(root, "run-zip").unwrap());
    let manifest = zip_manifest(&entries);
    assert!(
        manifest["code"]["final_reachable_from"].is_null(),
        "{manifest}"
    );
    assert!(entries["git/changes.diff"].contains("+branch only code"));
    let stored = manifest["versions"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|version| version["stored"].as_str())
        .collect::<Vec<_>>();
    assert_eq!(stored.len(), 1, "{manifest}");
    assert!(entries[stored[0]].contains("branch only prompt"));

    // A tag keeps the commit, so the archive then holds a reference only.
    let tagged = ZipFixture::committed_zip_fixture();
    zip_git(&tagged.root, &["checkout", "-q", "-b", "topic"]);
    fs::write(tagged.root.join("code.txt"), "tagged code\n").unwrap();
    zip_git(&tagged.root, &["add", "-A"]);
    zip_git(&tagged.root, &["commit", "-q", "-m", "tagged"]);
    zip_git(&tagged.root, &["tag", "kept"]);
    tagged.start_zip_run(&tagged.root, "run-zip", json!({}));
    tagged.end_zip_run(&tagged.root, "run-zip");
    let entries = zip_entries(&tagged.assemble_zip(&tagged.root, "run-zip").unwrap());
    let manifest = zip_manifest(&entries);
    assert_eq!(manifest["code"]["final_reachable_from"], "refs/tags/kept");
    assert!(!entries.contains_key("git/changes.diff"));
}

#[test]
fn report_zip_lands_in_the_verified_primary_checkout() {
    let named = |archive: &RunArchive, end: &Value| {
        let time = super::super::test_engine::utc_rfc3339(
            UNIX_EPOCH + std::time::Duration::from_millis(end["end_unix_ms"].as_u64().unwrap()),
        )
        .replace(['-', ':', '.'], "");
        assert_eq!(time.len(), "20261118T084530123Z".len());
        assert_eq!(
            archive.path.file_name().unwrap().to_string_lossy(),
            format!("{time}__zip__run-zip.zip")
        );
    };
    let normal = ZipFixture::committed_zip_fixture();
    normal.start_zip_run(&normal.root, "run-zip", json!({}));
    let end = normal.end_zip_run(&normal.root, "run-zip");
    let archive = normal.assemble_zip(&normal.root, "run-zip").unwrap();
    assert_eq!(
        archive.path.parent().unwrap(),
        normal.root.join(".dev/reports/evidences")
    );
    named(&archive, &end);

    let linked = ZipFixture::committed_zip_fixture();
    let worktree = linked.root.parent().unwrap().join("linked");
    zip_git(
        &linked.root,
        &[
            "worktree",
            "add",
            "-q",
            "--detach",
            comparable_path(&worktree).to_str().unwrap(),
        ],
    );
    let worktree = worktree.canonicalize().unwrap();
    linked.start_zip_run(&worktree, "run-zip", json!({}));
    let end = linked.end_zip_run(&worktree, "run-zip");
    let archive = linked.assemble_zip(&worktree, "run-zip").unwrap();
    assert_eq!(
        archive.path.parent().unwrap(),
        linked.root.join(".dev/reports/evidences")
    );
    named(&archive, &end);
    assert!(!worktree.join(".dev/reports").exists());

    let data = tempfile::tempdir().unwrap();
    let separate = data.path().join("data.git");
    let option = format!(
        "--separate-git-dir={}",
        comparable_path(&separate).display()
    );
    let moved = ZipFixture::with_init(&[&option]);
    moved.start_zip_run(&moved.root, "run-zip", json!({}));
    moved.end_zip_run(&moved.root, "run-zip");
    let archive = moved.assemble_zip(&moved.root, "run-zip").unwrap();
    assert_eq!(
        archive.path.parent().unwrap(),
        moved.root.join(".dev/reports/evidences")
    );

    let worktree = moved.root.parent().unwrap().join("linked");
    zip_git(
        &moved.root,
        &[
            "worktree",
            "add",
            "-q",
            "--detach",
            comparable_path(&worktree).to_str().unwrap(),
        ],
    );
    let worktree = worktree.canonicalize().unwrap();
    moved.start_zip_run(&worktree, "run-linked", json!({}));
    moved.end_zip_run(&worktree, "run-linked");
    let receipt = worktree.join(".dev/pipeline/zip/preflight.receipt.md");
    let before = fs::read(&receipt).unwrap();
    let error = moved
        .assemble_zip(&worktree, "run-linked")
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("primary checkout path is unverified"),
        "{error}"
    );
    assert_eq!(fs::read(&receipt).unwrap(), before);
    assert!(!worktree.join(".dev/reports").exists());
}

#[test]
fn report_zip_refuses_missing_and_non_text_sources() {
    for (setup, why) in [
        ("missing", "uncovered registered source"),
        ("binary", "non-text archive source"),
    ] {
        let fixture = ZipFixture::committed_zip_fixture();
        fixture.start_zip_run(&fixture.root, "run-zip", json!({}));
        let output = fixture.root.join(".dev/pipeline/zip/output.log");
        if setup == "missing" {
            fixture.record_zip_attempt(
                "run-zip",
                "output",
                "test-1",
                json!({"stdout_path":output}),
            );
        } else {
            fs::write(&output, [0xff, 0xfe, 0x00]).unwrap();
        }
        fixture.end_zip_run(&fixture.root, "run-zip");
        let error = fixture
            .assemble_zip(&fixture.root, "run-zip")
            .unwrap_err()
            .to_string();
        assert!(error.contains(why), "{setup}: {error}");
        assert!(fixture.evidences().is_empty());
        assert_eq!(output.exists(), setup == "binary");
    }
}

#[test]
fn report_zip_failures_keep_sources_and_retry_identically() {
    let fixture = ZipFixture::committed_zip_fixture();
    fixture.start_zip_run(&fixture.root, "run-zip", json!({}));
    let output = fixture.root.join(".dev/pipeline/zip/output.log");
    fs::write(&output, "kept output\n").unwrap();
    fixture.end_zip_run(&fixture.root, "run-zip");
    let reports = fixture.root.join(".dev/reports");

    fs::write(&reports, "not a directory").unwrap();
    assert!(fixture.assemble_zip(&fixture.root, "run-zip").is_err());
    fs::remove_file(&reports).unwrap();

    ARCHIVE_WRITE_HOOK.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(|path: &Path| {
            fs::write(path, "corrupted").unwrap();
        }));
    });
    let error = fixture
        .assemble_zip(&fixture.root, "run-zip")
        .unwrap_err()
        .to_string();
    assert!(error.contains("read-back differs"), "{error}");
    assert!(fixture.evidences().is_empty());

    fs::write(&output, "changed output\n").unwrap();
    let error = fixture
        .assemble_zip(&fixture.root, "run-zip")
        .unwrap_err()
        .to_string();
    assert!(error.contains("changed after selection"), "{error}");
    fs::remove_file(&output).unwrap();
    let error = fixture
        .assemble_zip(&fixture.root, "run-zip")
        .unwrap_err()
        .to_string();
    assert!(error.contains("missing required source"), "{error}");
    assert!(fixture.evidences().is_empty());
    fs::write(&output, "kept output\n").unwrap();

    let first = fixture.assemble_zip(&fixture.root, "run-zip").unwrap();
    let name = fixture.evidences();
    assert_eq!(name.len(), 1);
    let bytes = fs::read(&first.path).unwrap();
    let again = fixture.assemble_zip(&fixture.root, "run-zip").unwrap();
    assert_eq!((&again.path, &again.sha256), (&first.path, &first.sha256));
    fs::remove_file(&first.path).unwrap();
    let rebuilt = fixture.assemble_zip(&fixture.root, "run-zip").unwrap();
    assert_eq!(rebuilt.path, first.path);
    assert_eq!(fs::read(&rebuilt.path).unwrap(), bytes);

    fs::write(&first.path, "another archive").unwrap();
    let error = fixture
        .assemble_zip(&fixture.root, "run-zip")
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("a different archive already has the name"),
        "{error}"
    );
    assert_eq!(fs::read(&first.path).unwrap(), b"another archive");
    assert_eq!(fixture.evidences(), name);
    assert!(verify_run_archive(&fixture.root, &ArchiveIdentity::Run("run-zip".into())).is_err());
    assert_eq!(fs::read(&output).unwrap(), b"kept output\n");
}

#[test]
fn report_zip_metrics_match_direct_calls_and_survive_late_usage() {
    use pipeline::report::metrics;
    let fixture = ZipFixture::committed_zip_fixture();
    fixture.start_zip_run(&fixture.root, "run-zip", json!({}));
    fixture.record_zip_attempt("run-zip", "test-first", "test-1", json!({"outcome":"fail"}));
    fixture.record_zip_usage("run-zip", "usage-first", "test-1", 1);
    let end = fixture.end_zip_run(&fixture.root, "run-zip");
    let cutoff = end["cutoff_unix_ms"].as_u64().unwrap();
    let archive = fixture.assemble_zip(&fixture.root, "run-zip").unwrap();
    let entries = zip_entries(&archive);

    let frozen = pipeline::report::freeze_inputs_at(&fixture.common, "run-zip", cutoff).unwrap();
    let input = MetricInput::from_frozen(&frozen).unwrap();
    let roster = pipeline::report::evidence::embedded_roster();
    let direct = [
        (
            "state-consistency",
            format!("{:#?}\n", metrics::state_consistency(&input, "actual")),
        ),
        (
            "receipt-rejection",
            format!("{:#?}\n", metrics::receipt_rejection(&input, "actual")),
        ),
        (
            "security",
            format!("{:#?}\n", metrics::security(&input, "actual").unwrap()),
        ),
        (
            "correctness",
            format!("{:#?}\n", metrics::correctness(&input, "actual").unwrap()),
        ),
        (
            "cost-efficiency",
            format!(
                "{:#?}\n",
                metrics::cost_efficiency(&input, "actual").unwrap()
            ),
        ),
        (
            "failure-recovery",
            format!(
                "{:#?}\n",
                metrics::failure_recovery(&input, "actual").unwrap()
            ),
        ),
        (
            "correction-effectiveness",
            format!(
                "{:#?}\n",
                metrics::correction_effectiveness(&input, "actual", CorrectionScope::Run).unwrap()
            ),
        ),
        (
            "design-effectiveness",
            format!(
                "{:#?}\n",
                pipeline::report::design::design_effectiveness(&input, "actual", roster).unwrap()
            ),
        ),
    ];
    for (name, expected) in direct {
        assert_eq!(entries[&format!("metrics/{name}.txt")], expected, "{name}");
    }

    fixture.record_zip_usage("run-zip", "usage-late", "test-1", cutoff + 10);
    fs::remove_file(&archive.path).unwrap();
    let retried = fixture.assemble_zip(&fixture.root, "run-zip").unwrap();
    assert_eq!(retried.sha256, archive.sha256);
}

#[test]
fn report_zip_marks_an_entry_archive_without_inventing_a_run() {
    let fixture = ZipFixture::committed_zip_fixture();
    let prompt = fixture.root.join(".dev/plans/zip.prompt.md");
    let refused = PipelineObservation::start(&fixture.root, &prompt, json!({}))
        .unwrap()
        .finish_entry(
            gal_engine::ExitCode::Error,
            json!({}),
            EntryNote {
                kind: "preflight",
                prompt_sha256: digest_bytes(ZipFixture::PLAN.as_bytes()),
                root: None,
                evidence: json!({"reason":"observed refusal"}),
            },
        )
        .unwrap();
    let scope = entry_id(&refused).unwrap();
    let ended = now();
    let mut terminal = event(
        &scope,
        &refused,
        TERMINAL_EVENT,
        "pipeline",
        TERMINAL_EVENT,
        json!({"plan_scope":"zip","source_worktree":fixture.root,"outcome":"refused",
                "end_unix_ms":ended,"cutoff_unix_ms":ended}),
    );
    terminal.recorded_at_unix_ms = ended;
    fixture.publish_zip_record(&terminal);

    let identity = ArchiveIdentity::Entry(refused.clone());
    let archive = assemble_run_archive(&fixture.root, &identity).unwrap();
    assert!(archive
        .path
        .to_string_lossy()
        .ends_with(&format!("__zip__{refused}.zip")));
    let entries = zip_entries(&archive);
    let manifest = zip_manifest(&entries);
    assert_eq!(manifest["identity"]["kind"], "entry");
    assert!(manifest["metrics"]["not_applicable"].is_string());
    assert!(manifest["code"]["not_applicable"].is_string());
    assert!(!entries.keys().any(|name| name.starts_with("metrics/")));
    assert!(entries
        .values()
        .any(|body| body.contains("observed refusal")));
    assert!(!fixture.common.join("gal/usage/v1").exists());
    verify_run_archive(&fixture.root, &identity).unwrap();
}

/// Writes files below the `zip` run scope and returns the scope directory.
fn write_cleanup_files(fixture: &ZipFixture, files: &[(&str, &str)]) -> PathBuf {
    let scope = fixture.root.join(".dev/pipeline/zip");
    for (name, body) in files {
        let path = scope.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    }
    scope
}

/// Every saved record, usage file and archive record of the repository.
fn saved_cleanup_state(common: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut pending = vec![common.join("gal")];
    let mut state = BTreeMap::new();
    while let Some(directory) = pending.pop() {
        for entry in fs::read_dir(directory).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                pending.push(path);
            } else if !path.to_string_lossy().ends_with("lock") {
                state.insert(path.clone(), fs::read(path).unwrap());
            }
        }
    }
    state
}

fn cleanup_names(paths: &[PathBuf]) -> Vec<String> {
    let mut names: Vec<_> = paths
        .iter()
        .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// Makes the removal of one file fail until the returned release runs.
fn pin_cleanup_file(path: &Path) -> Box<dyn FnOnce()> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // Shares read and write access but not delete access.
        let held = fs::OpenOptions::new()
            .read(true)
            .share_mode(0x1 | 0x2)
            .open(path)
            .unwrap();
        Box::new(move || drop(held))
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let parent = path.parent().unwrap().to_path_buf();
        let mode = |bits| fs::Permissions::from_mode(bits);
        fs::set_permissions(&parent, mode(0o555)).unwrap();
        Box::new(move || fs::set_permissions(&parent, mode(0o755)).unwrap())
    }
}

#[test]
fn report_cleanup_removes_unchanged_members_and_finishes_on_retry() {
    let fixture = ZipFixture::committed_zip_fixture();
    let root = &fixture.root;
    fixture.start_zip_run(root, "run-zip", json!({}));
    let scope = write_cleanup_files(
        &fixture,
        &[
            ("task-a/executor.log", "executor log"),
            ("pinned/output.log", "pinned output"),
            ("changed.log", "archived text"),
        ],
    );
    fs::create_dir(scope.join(".operation-custody")).unwrap();
    fs::create_dir(scope.join(".coordinator-revision-lock")).unwrap();
    let external = root.join(".dev/out/shared.log");
    fs::create_dir_all(external.parent().unwrap()).unwrap();
    fs::write(&external, "external output").unwrap();
    fixture.record_zip_attempt(
        "run-zip",
        "external-output",
        "test-1",
        json!({"stdout_path":external}),
    );
    fs::remove_dir(scope.join(".coordinator-revision-lock")).unwrap();
    fixture.end_zip_run(root, "run-zip");
    fs::create_dir(scope.join(".coordinator-revision-lock")).unwrap();
    let archive = fixture.assemble_zip(root, "run-zip").unwrap();
    let zip = fs::read(&archive.path).unwrap();
    let saved = saved_cleanup_state(&fixture.common);
    let identity = ArchiveIdentity::Run("run-zip".into());

    fs::write(scope.join("changed.log"), "changed text").unwrap();
    let release = pin_cleanup_file(&scope.join("pinned/output.log"));
    let first = clean_archived_run(root, &identity).unwrap();
    assert_eq!(
        cleanup_names(&first.removed),
        ["executor.log", "preflight.receipt.md"]
    );
    let report = first.incomplete.join("\n");
    assert_eq!(first.incomplete.len(), 2, "{report}");
    assert!(
        report.contains("changed.log: the content changed"),
        "{report}"
    );
    assert!(report.contains("pinned/output.log: "), "{report}");
    assert!(scope.join("pinned/output.log").exists());
    assert!(!scope.join("task-a").exists());
    release();

    fs::write(scope.join("changed.log"), "archived text").unwrap();
    let second = clean_archived_run(root, &identity).unwrap();
    assert_eq!(
        cleanup_names(&second.removed),
        ["changed.log", "output.log"]
    );
    assert!(second.incomplete.is_empty(), "{:?}", second.incomplete);
    let third = clean_archived_run(root, &identity).unwrap();
    assert!(third.removed.is_empty() && third.incomplete.is_empty());

    assert!(!scope.join("pinned").exists());
    assert!(scope.join(".operation-custody").is_dir());
    assert!(scope.join(".coordinator-revision-lock").is_dir());
    assert_eq!(fs::read(&external).unwrap(), b"external output");
    assert_eq!(
        fs::read_to_string(root.join(".dev/plans/zip.prompt.md")).unwrap(),
        ZipFixture::PLAN
    );
    assert_eq!(fs::read(&archive.path).unwrap(), zip);
    assert_eq!(saved_cleanup_state(&fixture.common), saved);
    verify_run_archive(root, &identity).unwrap();
}

#[test]
fn report_cleanup_keeps_what_a_newer_run_of_the_scope_owns() {
    use gal_foundation::platform::create_dir_link;
    let fixture = ZipFixture::committed_zip_fixture();
    let root = &fixture.root;
    fixture.start_zip_run(root, "run-zip", json!({}));
    let scope = write_cleanup_files(
        &fixture,
        &[("old.log", "old output"), ("same.log", "same bytes")],
    );
    let external = tempfile::tempdir().unwrap();
    fs::write(external.path().join("sentinel.txt"), "sentinel").unwrap();
    fs::create_dir_all(scope.join("task-a/red-proof")).unwrap();
    let link = scope.join("task-a/red-proof/external");
    create_dir_link(external.path(), &link).unwrap();
    fixture.end_zip_run(root, "run-zip");
    let archive = fixture.assemble_zip(root, "run-zip").unwrap();
    let zip = fs::read(&archive.path).unwrap();

    // The next generation starts later than the margin and reuses two paths.
    std::thread::sleep(std::time::Duration::from_millis(300));
    fixture.start_zip_run(root, "run-next", json!({}));
    write_cleanup_files(
        &fixture,
        &[("same.log", "same bytes"), ("new.log", "new output")],
    );
    let saved = saved_cleanup_state(&fixture.common);

    let identity = ArchiveIdentity::Run("run-zip".into());
    let cleanup = clean_archived_run(root, &identity).unwrap();
    assert_eq!(cleanup_names(&cleanup.removed), ["old.log"]);
    let report = cleanup.incomplete.join("\n");
    assert_eq!(cleanup.incomplete.len(), 3, "{report}");
    for kept in [
        "same.log: a newer run may have reused",
        "preflight.receipt.md: a newer run may have reused",
        "external: link node of a shared scope",
    ] {
        assert!(report.contains(kept), "{kept}: {report}");
    }
    assert_eq!(fs::read(scope.join("new.log")).unwrap(), b"new output");
    assert_eq!(
        fs::read(scope.join("preflight.receipt.md")).unwrap(),
        b"run_id: run-next\n"
    );
    assert!(link.join("sentinel.txt").exists());
    assert_eq!(saved_cleanup_state(&fixture.common), saved);
    assert_eq!(fs::read(&archive.path).unwrap(), zip);
    let receipt = scope.join("preflight.receipt.md");
    assert!(lookup_run_generation(&fixture.common, &receipt, "run-next")
        .unwrap()
        .is_some());
}

#[test]
fn report_cleanup_removes_link_nodes_without_opening_their_targets() {
    use gal_foundation::platform::create_dir_link;
    let fixture = ZipFixture::committed_zip_fixture();
    let root = &fixture.root;
    fixture.start_zip_run(root, "run-zip", json!({}));
    let scope = write_cleanup_files(&fixture, &[("swapped", "archived file")]);
    let external = tempfile::tempdir().unwrap();
    fs::write(external.path().join("sentinel.txt"), "sentinel").unwrap();
    fs::create_dir_all(scope.join("task-a/red-proof")).unwrap();
    create_dir_link(external.path(), &scope.join("task-a/red-proof/external")).unwrap();
    fixture.end_zip_run(root, "run-zip");
    fixture.assemble_zip(root, "run-zip").unwrap();
    fs::remove_file(scope.join("swapped")).unwrap();
    create_dir_link(external.path(), &scope.join("swapped")).unwrap();

    let cleanup = clean_archived_run(root, &ArchiveIdentity::Run("run-zip".into())).unwrap();
    assert_eq!(
        cleanup_names(&cleanup.removed),
        ["external", "preflight.receipt.md"]
    );
    let report = cleanup.incomplete.join("\n");
    assert_eq!(cleanup.incomplete.len(), 1, "{report}");
    assert!(report.contains("swapped"), "{report}");
    assert!(fs::symlink_metadata(scope.join("swapped")).is_ok());
    assert!(!scope.join("task-a").exists());
    assert_eq!(
        fs::read(external.path().join("sentinel.txt")).unwrap(),
        b"sentinel"
    );
}

#[test]
fn report_archive_reads_no_pointer_from_captured_process_output() {
    let log = "test-runs/run-1/stages/00-00-metadata/stdout.log";
    for (name, captured) in [(log, true), ("evidence.json", false)] {
        let fixture = ZipFixture::committed_zip_fixture();
        let root = &fixture.root;
        fixture.start_zip_run(root, "run-zip", json!({}));
        let gone = root.join("gal-selection-base-gone/Cargo.toml");
        let body = json!({"packages":[{"manifest_path":gone}]}).to_string();
        write_cleanup_files(&fixture, &[(name, &body)]);
        fixture.end_zip_run(root, "run-zip");
        let archive = fixture.assemble_zip(root, "run-zip");
        if captured {
            // The log is archived as a file and registers no pointer.
            archive.unwrap();
        } else {
            // The same text in an evidence file is a registered pointer to a missing file.
            let error = archive.unwrap_err().to_string();
            assert!(error.contains("uncovered registered source"), "{error}");
        }
    }
}

#[test]
fn report_cleanup_refuses_writers_and_unverified_archives_without_removing() {
    let fixture = ZipFixture::committed_zip_fixture();
    let root = &fixture.root;
    fixture.start_zip_run(root, "run-zip", json!({}));
    let scope = write_cleanup_files(&fixture, &[("output.log", "kept output")]);
    fixture.end_zip_run(root, "run-zip");
    let identity = ArchiveIdentity::Run("run-zip".into());
    let rejected = |identity: &ArchiveIdentity, reason: &str| {
        let error = clean_archived_run(root, identity).unwrap_err().to_string();
        assert!(error.contains(reason), "{reason}: {error}");
        assert!(scope.join("output.log").exists());
        assert!(scope.join("preflight.receipt.md").exists());
    };
    rejected(&identity, "no saved archive selection");
    let archive = fixture.assemble_zip(root, "run-zip").unwrap();
    let zip = fs::read(&archive.path).unwrap();

    rejected(
        &ArchiveIdentity::Run("run-other".into()),
        "no terminal record",
    );
    fs::remove_file(&archive.path).unwrap();
    rejected(&identity, "archive unavailable");
    fs::write(&archive.path, "another archive").unwrap();
    rejected(&identity, "ZIP read");
    fs::write(&archive.path, &zip).unwrap();

    let held = archive_operation_lock(&fixture.common).unwrap();
    rejected(&identity, "active operation writer");
    drop(held);

    let operation = "op-00000000000000aa";
    let writer = |kind: &str| {
        fixture.publish_zip_record(&event(
            "run-zip",
            operation,
            &format!("{operation}-{kind}"),
            "finalize",
            &format!("operation-{kind}"),
            json!({}),
        ));
    };
    writer("begin");
    rejected(&identity, "active writer");
    writer("end");
    let cleanup = clean_archived_run(root, &identity).unwrap();
    assert!(cleanup.incomplete.is_empty(), "{:?}", cleanup.incomplete);
    assert!(!scope.join("output.log").exists());
}

#[test]
fn report_cleanup_of_an_entry_removes_only_its_registered_outputs() {
    let fixture = ZipFixture::committed_zip_fixture();
    let root = &fixture.root;
    let scope = write_cleanup_files(
        &fixture,
        &[
            ("refusal.log", "observed output"),
            ("unowned.log", "unowned output"),
        ],
    );
    let prompt = root.join(".dev/plans/zip.prompt.md");
    let refused = PipelineObservation::start(root, &prompt, json!({}))
        .unwrap()
        .finish_entry(
            gal_engine::ExitCode::Error,
            json!({}),
            EntryNote {
                kind: "preflight",
                prompt_sha256: digest_bytes(ZipFixture::PLAN.as_bytes()),
                root: None,
                evidence: json!({"stdout_path":scope.join("refusal.log")}),
            },
        )
        .unwrap();
    let ended = now();
    let mut terminal = event(
        &entry_id(&refused).unwrap(),
        &refused,
        TERMINAL_EVENT,
        "pipeline",
        TERMINAL_EVENT,
        json!({"plan_scope":"zip","source_worktree":root,"outcome":"refused",
                "end_unix_ms":ended,"cutoff_unix_ms":ended}),
    );
    terminal.recorded_at_unix_ms = ended;
    fixture.publish_zip_record(&terminal);
    let identity = ArchiveIdentity::Entry(refused);
    assemble_run_archive(root, &identity).unwrap();

    let cleanup = clean_archived_run(root, &identity).unwrap();
    assert_eq!(cleanup_names(&cleanup.removed), ["refusal.log"]);
    assert!(cleanup.incomplete.is_empty(), "{:?}", cleanup.incomplete);
    assert!(scope.join("unowned.log").exists());
}

/// The replacement loop as it was before `SnapshotReferences`, kept as the reference.
fn reference_snapshot_replace(contents: &[Value], mut text: String) -> String {
    for content in contents {
        let mut snapshots = Vec::new();
        snapshot_texts(content, &mut snapshots, "");
        for (_, body) in snapshots {
            let reference = format!("version_sha256 {}", digest_bytes(body.as_bytes()));
            text = text.replace(&format!("{body:?}"), &format!("{reference:?}"));
        }
    }
    text
}

fn snapshot_record(source: &str, prompt: Option<&str>) -> Value {
    match prompt {
        Some(prompt) => json!({"source_snapshot":source,
                "nested":{"prompt_snapshot":prompt},"other":"ignored"}),
        None => json!({"list":[{"source_snapshot":source}]}),
    }
}

fn assert_snapshot_references_match(contents: &[Value], texts: &[String]) {
    let references = SnapshotReferences::new(contents);
    for text in texts {
        assert_eq!(
            references.apply(text.clone()),
            reference_snapshot_replace(contents, text.clone()),
            "text: {text:?}"
        );
    }
}

#[test]
fn snapshot_references_match_the_per_record_replacement() {
    let quoted = |body: &str| format!("{body:?}");
    let reference_of = |body: &str| format!("version_sha256 {}", digest_bytes(body.as_bytes()));
    // A body whose quoted form is exactly another body's quoted replacement.
    let chained = reference_of("a");
    let contents = vec![
        snapshot_record("x", Some("x")),
        snapshot_record("a", None),
        snapshot_record("", Some("ab")),
        snapshot_record("b", Some("a")),
        snapshot_record(&chained, None),
        snapshot_record("x", None),
        snapshot_record("say \"hi\"\n\\", Some("x")),
        snapshot_record("ab", Some("")),
        json!({"no":"snapshots"}),
        snapshot_record(&chained, Some("b")),
    ];
    let texts = vec![
        String::new(),
        "nothing to replace".to_owned(),
        quoted("x"),
        // The replacement of "x" ends in a quote that forms a new "x" with the tail, so a
        // repeated pattern is not a no-op here.
        "\"x\"x\"".to_owned(),
        "\"x\"x\"x\"x\"".to_owned(),
        format!("{} and {} and {}", quoted("a"), quoted("ab"), quoted("b")),
        format!("{}{}{}", quoted(""), quoted(""), quoted("")),
        "\"\"\"\"\"".to_owned(),
        format!("prefix {} suffix {}", quoted(&chained), quoted("a")),
        format!("{}|{}", quoted("say \"hi\"\n\\"), quoted("x")),
    ];
    assert_snapshot_references_match(&contents, &texts);
    // The repeated "x" really changes the text a second time.
    let once = "\"x\"x\"".replace(&quoted("x"), &quoted(&reference_of("x")));
    assert_ne!(
        SnapshotReferences::new(&contents).apply("\"x\"x\"".to_owned()),
        once
    );
    // Without records the text is unchanged.
    assert_eq!(
        SnapshotReferences::new(std::iter::empty::<&Value>()).apply("\"x\"".to_owned()),
        "\"x\""
    );
}

#[test]
fn snapshot_references_match_on_a_large_record_set() {
    let mut seed = 0x2545_f491_4f6c_dd1d_u64;
    let mut next = move |bound: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % bound as u64) as usize
    };
    let bodies: Vec<String> = (0..300)
        .map(|index| match index % 5 {
            0 => format!("plan {index}"),
            1 => format!("plan {}", index / 2),
            2 => String::new(),
            3 => format!("x{}\"", "x".repeat(index % 7)),
            _ => format!("# Prompt {index}\nline \"{index}\"\n"),
        })
        .collect();
    let contents: Vec<Value> = (0..4000)
        .map(|_| {
            let source = &bodies[next(bodies.len())];
            if next(3) == 0 {
                snapshot_record(source, None)
            } else {
                snapshot_record(source, Some(&bodies[next(bodies.len())]))
            }
        })
        .collect();
    let texts: Vec<String> = (0..4)
        .map(|_| {
            let mut text = String::new();
            for _ in 0..400 {
                match next(3) {
                    0 => text.push_str(&format!("{:?}", bodies[next(bodies.len())])),
                    1 => text.push_str("\"x\"x\""),
                    _ => text.push_str(" filler "),
                }
            }
            text
        })
        .collect();
    assert_snapshot_references_match(&contents, &texts);
}

/// The name the old linear scan chose for an unnamed item with this digest.
fn reference_files_item(items: &BTreeMap<String, Value>, sha256: &str) -> Option<String> {
    items
        .iter()
        .find(|(name, item)| name.starts_with("files/") && item["sha256"] == sha256)
        .map(|(name, _)| name.clone())
}

fn packaged_sha256(text: &str) -> String {
    let sealed = archived_source(SourceClass::Live, Path::new("label"), text.as_bytes())
        .expect("inline text is archivable");
    digest_bytes(sealed.content.unwrap_or_default().as_bytes())
}

/// Adds one inline item and checks the chosen name and the index against the old scan.
fn add_and_compare(
    items: &mut ArchiveItems<'_>,
    name: Option<&str>,
    label: &str,
    text: &str,
) -> Result<String, CaptureError> {
    let sha256 = packaged_sha256(text);
    let expected = if name.is_none() {
        reference_files_item(&items.items, &sha256)
    } else {
        None
    };
    let chosen = items.add_archive_item(
        name.map(str::to_owned),
        label,
        "run",
        json!({"inline":text}),
    );
    if let (Some(expected), Ok(chosen)) = (expected, &chosen) {
        assert_eq!(chosen, &expected);
    }
    assert_eq!(
        items.files_item_with(&sha256).cloned(),
        reference_files_item(&items.items, &sha256)
    );
    chosen
}

#[test]
fn files_index_matches_the_first_scanned_item() {
    let base = Path::new(".");
    let mut items = ArchiveItems::new(base, base);
    let one = packaged_sha256("one");
    // An explicit files/ name that sorts after the name an unnamed item would get.
    add_and_compare(&mut items, Some("files/zzz"), "a/one.txt", "one").unwrap();
    assert_eq!(
        add_and_compare(&mut items, None, "b/one.txt", "one").unwrap(),
        "files/zzz"
    );
    // An explicit name that sorts first takes over.
    add_and_compare(&mut items, Some("files/aaa"), "c/one.txt", "one").unwrap();
    assert_eq!(
        add_and_compare(&mut items, None, "d/one.txt", "one").unwrap(),
        "files/aaa"
    );
    // Names outside files/ never count.
    add_and_compare(&mut items, Some("versions/000"), "v", "two").unwrap();
    let two = add_and_compare(&mut items, None, "dir\\two.txt", "two").unwrap();
    assert!(two.starts_with("files/"), "{two}");
    // A name clash with other bytes is refused and changes nothing.
    assert!(add_and_compare(&mut items, Some("files/aaa"), "e", "three").is_err());
    assert_eq!(items.files_item_with(&one), Some(&"files/aaa".to_owned()));
    // Re-adding an existing name with the same bytes keeps the index.
    add_and_compare(&mut items, Some("files/zzz"), "f/one.txt", "one").unwrap();
    assert_eq!(
        add_and_compare(&mut items, None, "g/one.txt", "one").unwrap(),
        "files/aaa"
    );
    assert_eq!(
        items.items["files/aaa"]["origins"].as_array().map(Vec::len),
        Some(3)
    );
}

#[test]
fn files_index_matches_the_scan_on_many_items() {
    let base = Path::new(".");
    let mut items = ArchiveItems::new(base, base);
    let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
    let mut next = move |bound: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % bound as u64) as usize
    };
    let contents: Vec<String> = (0..600).map(|index| format!("content {index}")).collect();
    let mut chosen = Vec::new();
    for step in 0..20_000 {
        let text = &contents[next(contents.len())];
        let label = format!("dir/file-{step}.txt");
        let name = match next(10) {
            0 => Some(format!("files/explicit-{}", next(2000))),
            1 => Some(format!("versions/{}", next(2000))),
            _ => None,
        };
        let sha256 = packaged_sha256(text);
        // The full scan is quadratic, so compare it on a sample of steps here and on every
        // digest at the end.
        let expected = (name.is_none() && step % 97 == 0)
            .then(|| reference_files_item(&items.items, &sha256))
            .flatten();
        let result = items.add_archive_item(name.clone(), &label, "run", json!({"inline":text}));
        if let (Some(expected), Ok(result)) = (expected, &result) {
            assert_eq!(result, &expected);
        }
        chosen.push((sha256, result.is_ok()));
    }
    for text in &contents {
        let sha256 = packaged_sha256(text);
        assert_eq!(
            items.files_item_with(&sha256).cloned(),
            reference_files_item(&items.items, &sha256)
        );
    }
    assert!(
        chosen.iter().any(|(_, ok)| !ok),
        "the fixture should hit name clashes"
    );
}

/// Source files for the parallel archive tests: shared bodies, JSON with secret fields,
/// redactable text, a non-text file and a missing file, each with an optional explicit name.
fn parallel_archive_fixture(root: &Path) -> Vec<(Option<String>, String, Value)> {
    let mut sources = Vec::new();
    for index in 0..240_usize {
        let path = root.join(format!("dir-{}/file-{index}.txt", index % 7));
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        match index % 6 {
            0 => fs::write(&path, format!("shared body {}", index % 5)).unwrap(),
            1 => fs::write(
                &path,
                format!(r#"{{"api_token":"tok-{index}","argv":["--token","x"],"n":{index}}}"#),
            )
            .unwrap(),
            2 => fs::write(&path, format!("authorization: Bearer {index}\nline")).unwrap(),
            3 => fs::write(&path, [0xff, 0xfe, index as u8]).unwrap(),
            4 => {}
            _ => fs::write(&path, format!("plain {index}")).unwrap(),
        }
        let name = match index % 11 {
            0 => Some(format!("files/explicit-{}", index % 3)),
            1 => Some(format!("versions/{index}")),
            _ => None,
        };
        let label = run_archive_label(root, &path);
        sources.push((name, label, json!({"file":path})));
    }
    sources
}

#[test]
fn parallel_preparation_matches_sequential_archive_items() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let sources = parallel_archive_fixture(&root);

    let mut sequential = ArchiveItems::new(&root, &root);
    let expected: Vec<_> = sources
        .iter()
        .map(|(name, label, recipe)| {
            sequential
                .add_archive_item(name.clone(), label, "run", recipe.clone())
                .map_err(|error| error.to_string())
        })
        .collect();

    let mut parallel = ArchiveItems::new(&root, &root);
    let prepared = parallel_map(&sources, |(_, label, recipe)| {
        prepare_archive_item(&root, &root, label, recipe)
    });
    let actual: Vec<_> = sources
        .iter()
        .zip(prepared)
        .map(|((name, label, recipe), prepared)| {
            prepared
                .and_then(|prepared| {
                    parallel.insert_prepared(name.clone(), label, "run", recipe.clone(), prepared)
                })
                .map_err(|error| error.to_string())
        })
        .collect();

    assert_eq!(actual, expected);
    assert_eq!(parallel.items, sequential.items);
    assert_eq!(parallel.files_by_sha256, sequential.files_by_sha256);
    assert_eq!(
        serde_json::to_vec(&parallel.items).unwrap(),
        serde_json::to_vec(&sequential.items).unwrap()
    );
    // The fixture reaches shared bodies, read failures and name clashes.
    assert!(expected.iter().any(|result| result
        .as_ref()
        .is_err_and(|error| error.contains("missing required source"))));
    assert!(expected.iter().any(|result| result
        .as_ref()
        .is_err_and(|error| error.contains("non-text archive source"))));
    assert!(sequential
        .items
        .values()
        .any(|item| item["origins"].as_array().is_some_and(|all| all.len() > 1)));
}

#[test]
fn pending_read_ahead_matches_sequential_reads() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let mut paths: Vec<PathBuf> = parallel_archive_fixture(&root)
        .into_iter()
        .map(|(_, _, recipe)| PathBuf::from(recipe["file"].as_str().unwrap()))
        .collect();
    let excluded = root.join("target/out.txt");
    fs::create_dir_all(excluded.parent().unwrap()).unwrap();
    fs::write(&excluded, "build output").unwrap();
    paths.push(excluded.clone());
    let (own, other, scope) = ("run-own-1", "run-other-2", "demo");
    let scope_dir = root.join(".dev/pipeline").join(scope);
    for (relative, body) in [
        (
            "own.json",
            format!(r#"{{"run":"{own}","log_path":"x.log"}}"#),
        ),
        ("other.json", format!(r#"{{"run":"{other}"}}"#)),
        ("both.txt", format!("{own} {other}")),
        ("none.json", r#"{"n":1}"#.to_owned()),
        (
            "task-a/implement.prompt.bak",
            format!(r#"{{"run":"{own}"}}"#),
        ),
        (
            "task-a/host-attempts/attempt-1.json",
            format!(r#"{{"run":"{own}"}}"#),
        ),
        (
            "test-runs/one/stages/stdout.log",
            format!(r#"{{"run":"{own}"}}"#),
        ),
        ("broken.json", format!(r#"{{"run":"{own}""#)),
    ] {
        let path = scope_dir.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, body).unwrap();
        paths.push(path);
    }
    let others = vec![other.to_owned()];
    let item_parts = |item: PreparedItem| {
        (
            item.sha256,
            item.length,
            item.original_sha256,
            item.original_length,
        )
    };
    let cleaned_parts = |cleaned: Result<Option<CleanedHostArtifacts>, CaptureError>| {
        cleaned
            .map(|cleaned| {
                cleaned.map(|cleaned| (cleaned.snapshot, cleaned.spec, cleaned.may_lack_receipt))
            })
            .map_err(|error| error.to_string())
    };

    for own_run in [Some(own), None] {
        let context = PendingContext {
            own_run,
            others: &others,
            scope,
        };
        let read = read_pending_sources(&root, &root, &context, &paths);

        let read_paths: Vec<_> = read.iter().map(|(path, _)| path.clone()).collect();
        let expected_paths: Vec<_> = paths.iter().filter(|path| **path != excluded).collect();
        assert_eq!(read_paths.iter().collect::<Vec<_>>(), expected_paths);
        let mut parsed_count = 0;
        for (path, source) in read {
            // The steps of the sequential walk, computed one file at a time.
            let recipe = json!({"file":path});
            let raw = match recipe_bytes(&root, &root, &recipe) {
                Ok(raw) => raw,
                Err(error) => {
                    assert_eq!(
                        source.read.err().map(|error| error.to_string()),
                        Some(error.to_string())
                    );
                    continue;
                }
            };
            let read = source.read.unwrap();
            let text = String::from_utf8_lossy(&raw);
            let names_own = own_run.is_some_and(|run| text.contains(run));
            let foreign = !names_own && others.iter().any(|run| text.contains(run.as_str()));
            assert_eq!((read.names_own, read.foreign), (names_own, foreign));
            let prompt_backup = path.to_string_lossy().ends_with(".prompt.bak");
            assert_eq!(
                read.prompt_backup_sha256,
                prompt_backup.then(|| digest_bytes(&raw))
            );
            let prepared =
                prepare_archive_item(&root, &root, &run_archive_label(&root, &path), &recipe);
            let walk_parses = !foreign && !prompt_backup && prepared.is_ok();
            assert_eq!(
                read.prepared
                    .map(item_parts)
                    .map_err(|error| error.to_string()),
                prepared.map(item_parts).map_err(|error| error.to_string())
            );
            let parsed = if !walk_parses || captured_process_output(&path) {
                None
            } else {
                serde_json::from_slice::<Value>(&raw).ok()
            };
            parsed_count += usize::from(parsed.is_some());
            let cleaned = parsed
                .as_ref()
                .and(own_run)
                .map(|run| cleaned_host_artifacts(&path, &raw, &root, run, scope));
            assert_eq!(read.parsed, parsed);
            // An invalid host attempt manifest keeps its error for the walk to report.
            if own_run.is_some() && path.ends_with("host-attempts/attempt-1.json") {
                assert!(matches!(read.cleaned, Some(Err(_))));
            }
            assert_eq!(read.cleaned.map(cleaned_parts), cleaned.map(cleaned_parts));
        }
        assert!(parsed_count > 0);
    }
}

#[test]
fn origin_key_is_equal_exactly_when_values_are_equal() {
    let ordered: Value = serde_json::from_str(r#"{"a":1,"b":[2,"x"]}"#).unwrap();
    let reordered: Value = serde_json::from_str(r#"{"b":[2,"x"],"a":1}"#).unwrap();
    let values = vec![
        Value::Null,
        json!(true),
        json!(false),
        json!(0),
        json!(1),
        json!(-1),
        json!(0.0),
        json!(-0.0),
        json!(1.0),
        json!(-1.0),
        json!(1.5),
        json!(u64::MAX),
        json!(i64::MIN),
        json!(""),
        json!("1"),
        json!("u1"),
        json!("a"),
        json!("\""),
        json!("\\"),
        json!("\\\""),
        json!("a\",\"b"),
        json!("null"),
        json!([]),
        json!([1]),
        json!(["1"]),
        json!([1, 2]),
        json!([[1], 2]),
        json!([1, [2]]),
        json!(["a,b"]),
        json!(["a", "b"]),
        json!({}),
        json!({"a":1}),
        json!({"a":"1"}),
        json!({"a":1.0}),
        json!({"a":null}),
        json!({"b":1}),
        json!({"a":1,"b":2}),
        json!({"a\":1,\"b":2}),
        json!({"a":{"b":1}}),
        json!({"a":{"b":"1"}}),
        ordered,
        reordered,
        json!({"source":"a.json","membership":"run","original_sha256":null,
                "original_length":0,"recipe":{"file":"a.json"}}),
        json!({"source":"a.json","membership":"run","original_sha256":null,
                "original_length":0,"recipe":{"file":"b.json"}}),
        json!({"membership":"run","source":"a.json","original_length":0,
                "original_sha256":null,"recipe":{"file":"a.json"}}),
    ];
    for a in &values {
        for b in &values {
            assert_eq!(
                origin_key(a) == origin_key(b),
                a == b,
                "{a} and {b} disagree"
            );
        }
    }
}

#[test]
fn origin_index_keeps_the_origins_of_a_sequential_contains() {
    let base = Path::new(".");
    let mut items = ArchiveItems::new(base, base);
    let sha256 = packaged_sha256("");
    let prepared = || PreparedItem {
        sha256: sha256.clone(),
        length: 0,
        original_sha256: None,
        original_length: 0,
    };
    // Many sources with equal content share one files/ item. Every third insertion repeats
    // an earlier source, and a few use explicit names or another membership.
    let mut inserted: Vec<(String, Value)> = Vec::new();
    for index in 0..2000_usize {
        let source = if index % 3 == 2 { index / 7 } else { index };
        let label = format!(".dev/pipeline/scope/task-{source}/empty.json");
        let membership = if index % 11 == 0 { "context" } else { "run" };
        let name = (index % 97 == 0).then(|| format!("files/explicit-{}", index % 2));
        let recipe = json!({"file":label});
        let origin = json!({"source":label,"membership":membership,
                "original_sha256":Option::<String>::None,"original_length":0_usize,
                "recipe":recipe});
        let chosen = items
            .insert_prepared(name, &label, membership, recipe, prepared())
            .unwrap();
        inserted.push((chosen, origin));
    }
    let mut expected = items.items.clone();
    for item in expected.values_mut() {
        item["origins"] = json!([]);
    }
    let mut duplicates = 0;
    for (name, origin) in inserted {
        let origins = expected
            .get_mut(&name)
            .and_then(|item| item["origins"].as_array_mut())
            .unwrap();
        if origins.contains(&origin) {
            duplicates += 1;
        } else {
            origins.push(origin);
        }
    }
    assert!(duplicates > 0);
    assert!(expected.values().any(|item| item["origins"]
        .as_array()
        .is_some_and(|all| all.len() > 1000)));
    assert_eq!(items.items, expected);
    assert_eq!(
        serde_json::to_vec(&items.items).unwrap(),
        serde_json::to_vec(&expected).unwrap()
    );
}

#[test]
fn archive_timing_is_off_without_the_environment_variable() {
    let _guard = crate::commands::ENV_GUARD
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let prior = std::env::var_os("GAL_ARCHIVE_TIMING");
    std::env::remove_var("GAL_ARCHIVE_TIMING");
    let unset = archive_timing_from_env();
    let enabled = archive_timing_enabled();
    let stamp = archive_timing_stamp();
    std::env::set_var("GAL_ARCHIVE_TIMING", "0");
    let zero = archive_timing_from_env();
    match prior {
        Some(prior) => std::env::set_var("GAL_ARCHIVE_TIMING", prior),
        None => std::env::remove_var("GAL_ARCHIVE_TIMING"),
    }
    assert!(!unset);
    assert!(!enabled);
    assert!(stamp.is_none());
    assert!(!zero);
}

#[test]
fn parallel_map_keeps_input_order() {
    let inputs: Vec<u64> = (0..5_000).collect();
    let outputs = parallel_map(&inputs, |value| {
        if value % 13 == 0 {
            Err(format!("failed {value}"))
        } else {
            Ok(value * 3)
        }
    });
    let expected: Vec<_> = inputs
        .iter()
        .map(|value| {
            if value % 13 == 0 {
                Err(format!("failed {value}"))
            } else {
                Ok(value * 3)
            }
        })
        .collect();
    assert_eq!(outputs, expected);
    assert_eq!(
        outputs.into_iter().collect::<Result<Vec<_>, _>>(),
        Err("failed 0".to_owned())
    );
    assert!(parallel_map(&[] as &[u64], |value| *value).is_empty());
}

/// The redaction before the secret list and regexes were cached: it reads the given
/// environment pairs and compiles every pattern on each call.
fn reference_archive_redact(text: &str, vars: impl Iterator<Item = (String, String)>) -> String {
    let mut text = text.to_owned();
    let mut secrets: Vec<_> = vars
        .filter(|(key, value)| {
            let key = key.to_ascii_uppercase();
            !value.is_empty()
                && (key.ends_with("_TOKEN")
                    || key.ends_with("_SECRET")
                    || key.ends_with("_PASSWORD")
                    || key.ends_with("_API_KEY")
                    || key == "GAL_ARCHIVE_KNOWN_SECRET")
        })
        .map(|(_, value)| value)
        .collect();
    secrets.sort_by_key(|value| std::cmp::Reverse(value.len()));
    for secret in secrets {
        text = text.replace(&secret, "<redacted>");
    }
    let headers =
        regex::Regex::new(r"(?im)(authorization\s*[:=]\s*|proxy-authorization\s*[:=]\s*)[^\r\n]+")
            .expect("constant redaction regex");
    text = headers.replace_all(&text, "${1}<redacted>").into_owned();
    let credentials = regex::Regex::new(r#"(?i)((?:[a-z0-9_]*[_-])?(?:api[_-]?key|token|secret|password|passwd)[\"']?\s*[:=]\s*[\"']?)[^\s\"',;}]+"#).expect("constant redaction regex");
    text = credentials
        .replace_all(&text, "${1}<redacted>")
        .into_owned();
    let flags = regex::Regex::new(
        r#"(?i)(--(?:api[-_]?key|token|secret|password|authorization)(?:=|\s+)[\"']?)[^\s\"']+"#,
    )
    .expect("constant redaction regex");
    text = flags.replace_all(&text, "${1}<redacted>").into_owned();
    let tokens = regex::Regex::new(r"\b(?:sk-[A-Za-z0-9_-]+|gh[pousr]_[A-Za-z0-9_]+)\b")
        .expect("constant redaction regex");
    tokens.replace_all(&text, "<redacted>").into_owned()
}

#[test]
fn cached_archive_redaction_matches_the_per_call_reference() {
    let inputs = [
        "",
        "plain text without secrets",
        "Authorization: Bearer abc.def\nnext line",
        "proxy-authorization = Basic Zm9vOmJhcg==\r\nkeep",
        "AUTHORIZATION:x\nauthorization=y",
        "api_key=abc123 token: 'quoted' password=\"pw\" passwd=p; secret:s}",
        "MY_API-KEY = value, other",
        "run --token abc --api-key=xyz --password 'pw' --authorization=hdr --secret s",
        "keys sk-abc_DEF-123 and ghp_ABCdef123 gho_x ghs_y ghu_z ghr_w ghx_no",
        r#"{"token":"abc","nested":"api_key: v"}"#,
        "unicode 秘密 token=值 ok Ünïcödé sk-ünicode",
        "known plain-secret-value and short-one and plain-secret-value-longer",
        "env-short env-short-longer",
    ];
    let vars = || {
        vec![
            (
                "GAL_ARCHIVE_KNOWN_SECRET".to_owned(),
                "plain-secret-value".to_owned(),
            ),
            ("SHORT_TOKEN".to_owned(), "short-one".to_owned()),
            (
                "long_secret".to_owned(),
                "plain-secret-value-longer".to_owned(),
            ),
            ("A_PASSWORD".to_owned(), "env-short".to_owned()),
            ("B_API_KEY".to_owned(), "env-short".to_owned()),
            ("EMPTY_TOKEN".to_owned(), String::new()),
            ("NOT_A_SECRET_NAME".to_owned(), "plain".to_owned()),
            ("C_SECRET".to_owned(), "env-short-longer".to_owned()),
        ]
        .into_iter()
    };
    let injected = archive_secrets_from(vars());
    for input in inputs {
        assert_eq!(
            archive_redact_with(input, &injected),
            reference_archive_redact(input, vars()),
            "injected environment: {input:?}"
        );
        // The cached process environment must match a fresh read of the same environment.
        assert_eq!(
            archive_redact(input),
            reference_archive_redact(input, std::env::vars()),
            "process environment: {input:?}"
        );
    }
    assert_eq!(
        archive_redact_with("known plain-secret-value", &injected),
        "known <redacted>"
    );
}

#[test]
fn archive_operation_lock_waits_for_short_holder() {
    let dir = tempfile::tempdir().unwrap();
    let common = dir.path();
    let held = archive_operation_lock(common).unwrap();
    let common_c = common.to_path_buf();
    let releaser = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(40));
        drop(held);
    });
    let reacquired =
        archive_operation_lock_with_timeout(&common_c, std::time::Duration::from_secs(2)).unwrap();
    drop(reacquired);
    releaser.join().unwrap();
}

#[test]
fn operation_lock_wait_is_bounded_and_names_the_lock() {
    let dir = tempfile::tempdir().unwrap();
    let common = dir.path();
    let held = lock(common).unwrap();
    let started = Instant::now();
    let error = lock_with_timeout(common, Duration::from_millis(200)).unwrap_err();
    assert!(started.elapsed() < Duration::from_secs(5));
    assert!(error.0.starts_with("operation lock timeout: "), "{error}");
    assert!(error.0.contains(".operation-lock"), "{error}");

    let path = common.join("gal/evidence/v1/.operation-lock");
    let mut notices = Vec::new();
    let waited = wait_for_file_lock(&path, Duration::from_millis(2300), |line| {
        notices.push(line.to_owned())
    })
    .unwrap();
    assert!(matches!(waited, LockWait::TimedOut(_)));
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(notices[0].contains(".operation-lock"), "{notices:?}");
    assert!(notices[0].ends_with("waited 2 s"), "{notices:?}");

    drop(held);
    drop(lock_with_timeout(common, Duration::from_millis(200)).unwrap());
}

#[test]
fn report_zip_scan_and_zip_run_without_the_operation_lock() {
    let fixture = ZipFixture::committed_zip_fixture();
    fixture.start_zip_run(&fixture.root, "run-zip", json!({}));
    fs::write(
        fixture.root.join(".dev/pipeline/zip/output.log"),
        "kept output\n",
    )
    .unwrap();
    fixture.end_zip_run(&fixture.root, "run-zip");

    let free = std::rc::Rc::new(std::cell::Cell::new(0));
    let probe = |free: &std::rc::Rc<std::cell::Cell<u32>>| {
        let (free, common) = (free.clone(), fixture.common.clone());
        move || {
            drop(lock_with_timeout(&common, Duration::from_millis(200)).unwrap());
            free.set(free.get() + 1);
        }
    };
    let after_select = probe(&free);
    ARCHIVE_SELECT_HOOK.with(|hook| *hook.borrow_mut() = Some(Box::new(after_select)));
    let during_write = probe(&free);
    ARCHIVE_WRITE_HOOK.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(move |_: &Path| during_write()));
    });
    fixture.assemble_zip(&fixture.root, "run-zip").unwrap();
    assert_eq!(free.get(), 2);
}

#[test]
fn report_zip_keeps_the_selection_that_another_command_saved_first() {
    let fixture = ZipFixture::committed_zip_fixture();
    fixture.start_zip_run(&fixture.root, "run-zip", json!({}));
    fs::write(
        fixture.root.join(".dev/pipeline/zip/output.log"),
        "kept output\n",
    )
    .unwrap();
    fixture.end_zip_run(&fixture.root, "run-zip");

    let first = std::rc::Rc::new(std::cell::RefCell::new(None));
    let (saved, root) = (first.clone(), fixture.root.clone());
    ARCHIVE_SELECT_HOOK.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(move || {
            let archive =
                assemble_run_archive(&root, &ArchiveIdentity::Run("run-zip".into())).unwrap();
            *saved.borrow_mut() = Some((archive.path, archive.sha256));
        }));
    });
    let second = fixture.assemble_zip(&fixture.root, "run-zip").unwrap();
    assert_eq!(
        first.borrow().clone(),
        Some((second.path.clone(), second.sha256.clone()))
    );
    assert_eq!(fixture.evidences().len(), 1);
}

#[test]
fn report_cleanup_interrupts_an_operation_whose_owner_process_ended() {
    let fixture = ZipFixture::committed_zip_fixture();
    fixture.start_zip_run(&fixture.root, "run-zip", json!({}));
    let scope = write_cleanup_files(&fixture, &[("output.log", "kept output\n")]);
    fixture.end_zip_run(&fixture.root, "run-zip");
    let identity = ArchiveIdentity::Run("run-zip".into());
    fixture.assemble_zip(&fixture.root, "run-zip").unwrap();

    let mut child = std::process::Command::new("git")
        .arg("--version")
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let ended = child.id();
    child.wait().unwrap();
    let begin = |operation: &str, owner: Value| {
        fixture.publish_zip_record(&event(
            "run-zip",
            operation,
            &format!("{operation}-begin"),
            "planning",
            "operation-begin",
            json!({"owner_pid":owner,"owner_birth":null}),
        ));
    };

    // An operation without a recorded owner keeps refusing the cleanup.
    begin("op-00000000000000bb", Value::Null);
    let error = clean_archived_run(&fixture.root, &identity).unwrap_err();
    assert!(
        error.0.contains("active writer: op-00000000000000bb"),
        "{error}"
    );
    fixture.publish_zip_record(&event(
        "run-zip",
        "op-00000000000000bb",
        "op-00000000000000bb-end",
        "planning",
        "operation-end",
        json!({}),
    ));

    begin("op-00000000000000cc", json!(ended));
    let cleanup = clean_archived_run(&fixture.root, &identity).unwrap();
    assert!(cleanup.incomplete.is_empty(), "{:?}", cleanup.incomplete);
    assert!(!scope.join("output.log").exists());
    let interrupted = EvidenceStore::open(&fixture.common)
        .unwrap()
        .read("entry-00000000000000cc", "op-00000000000000cc-interrupted")
        .unwrap();
    assert_eq!(interrupted.source_kind, "operation-interrupted");
    assert_eq!(interrupted.content["ownership"], "dead");
}

#[test]
fn rebind_order_refuses_each_unproven_build_commit() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let git = |args: &[&str]| {
        let output = std::process::Command::new("git")
            .current_dir(root)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{args:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    };
    git(&["init", "-q"]);
    git(&["commit", "-q", "--allow-empty", "-m", "head"]);
    let head = git(&["rev-parse", "HEAD"]);
    git(&["commit", "-q", "--allow-empty", "-m", "later"]);
    let later = git(&["rev-parse", "HEAD"]);
    let refused = |head: &str, built_from: &str, why: &str| {
        let error = super::check_rebind_order(root, head, built_from).unwrap_err();
        assert!(error.contains(why), "{built_from}: {error}");
    };

    // A build commit that contains the verified head, or is that head, orders the rebind.
    super::check_rebind_order(root, &head, &later).unwrap();
    super::check_rebind_order(root, &head, &head).unwrap();
    // An empty stamp: the build had no git.
    refused(&head, "", "carries no build commit");
    // A dirty stamp: the commit does not describe the code that runs.
    refused(&head, &format!("{later}-dirty"), "uncommitted changes");
    // A short SHA is never compared.
    refused(&head, &later[..12], "not a full SHA");
    // A full SHA that this repository does not hold.
    refused(&head, &"0".repeat(40), "not in this repository");
    // A head that the build commit does not contain.
    refused(
        &later,
        &head,
        "not built from a commit that contains the verified head",
    );
}

#[path = "../../../build.rs"]
#[allow(dead_code)]
mod build_script;

#[test]
fn rebind_build_commit_ignores_only_dev_state() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let git = |args: &[&str]| {
        let output = std::process::Command::new("git")
            .current_dir(root)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{args:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    };
    git(&["init", "-q"]);
    std::fs::create_dir_all(root.join(".dev")).unwrap();
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(root.join(".dev/state.md"), "state\n").unwrap();
    std::fs::write(root.join("src/lib.rs"), "\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "-q", "-m", "head"]);
    let head = git(&["rev-parse", "HEAD"]);
    // Run from a subdirectory, as Cargo runs a build script from its package.
    let commit = || build_script::rebind_commit(&root.join("src"));
    assert_eq!(commit(), head);

    // Only `.dev/` changed, tracked and untracked: the rebind is accepted.
    std::fs::write(root.join(".dev/state.md"), "edited\n").unwrap();
    std::fs::write(root.join(".dev/new-plan.md"), "plan\n").unwrap();
    assert_eq!(commit(), head);
    super::check_rebind_order(root, &head, &commit()).unwrap();

    // A tracked change outside `.dev/`: the build is dirty and the rebind is refused.
    std::fs::write(root.join("src/lib.rs"), "fn changed() {}\n").unwrap();
    assert_eq!(commit(), format!("{head}-dirty"));
    let error = super::check_rebind_order(root, &head, &commit()).unwrap_err();
    assert!(error.contains("uncommitted changes"), "{error}");
    git(&["checkout", "--", "src/lib.rs"]);
    // An untracked file outside `.dev/`, also one named like it, is dirty too.
    for path in ["src/new.rs", ".devx", "src/.dev/x"] {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "\n").unwrap();
        assert_eq!(commit(), format!("{head}-dirty"), "{}", path.display());
        std::fs::remove_file(&path).unwrap();
    }
    assert_eq!(commit(), head);
}

/// Every embedding macro call in `text`, read from its name to its closing parenthesis, with the
/// line where it starts. A call split over several lines is read whole.
fn embedding_calls(text: &str) -> Vec<(usize, String)> {
    let mut calls = Vec::new();
    for macro_name in ["include_str!", "include_bytes!", "include_dir!", "include!"] {
        let mut from = 0;
        while let Some(at) = text[from..].find(macro_name) {
            let start = from + at;
            from = start + macro_name.len();
            let Some(open) = text[from..].find('(') else {
                break;
            };
            let mut depth = 0;
            let mut end = text.len();
            for (offset, character) in text[from + open..].char_indices() {
                match character {
                    '(' => depth += 1,
                    ')' => {
                        depth -= 1;
                        if depth == 0 {
                            end = from + open + offset + 1;
                            break;
                        }
                    }
                    _ => {}
                }
            }
            let line = text[..start].matches('\n').count() + 1;
            calls.push((line, text[start..end].to_owned()));
        }
    }
    calls
}

#[test]
fn embedding_calls_reads_a_call_split_over_lines() {
    // The macro name is assembled here, so the workspace guard does not read this sample.
    let text = format!(
        "let a = 1;\nconst S: &str = {}(\n    concat!(\"../../\", \".dev/state.md\")\n);\n",
        ["include", "_str!"].concat()
    );
    let calls = embedding_calls(&text);
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert_eq!(calls[0].0, 2);
    assert!(calls[0].1.contains(".dev/state.md"), "{calls:?}");
    assert!(calls[0].1.ends_with(")\n)"), "{calls:?}");
}

/// The rebind marker ignores `.dev/` only because no build input lives there. This fails when any
/// Rust source of the workspace starts to embed a `.dev/` path, also through a macro call split
/// over several lines, or when a Cargo build script names one.
#[test]
fn no_build_input_reaches_dev_state() {
    let workspace = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap();
    let names_dev = |text: &str| {
        text.contains(".dev/")
            || text.contains(".dev\\")
            || text.contains(".dev\"")
            || text.contains("\".dev")
    };
    let mut pending = vec![workspace.clone()];
    let mut findings = Vec::new();
    while let Some(directory) = pending.pop() {
        for entry in std::fs::read_dir(&directory).unwrap() {
            let path = entry.unwrap().path();
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            if path.is_dir() {
                // Build output, dependencies, git data and `.dev/` itself, which holds other
                // worktrees, are not sources of this workspace.
                if ![".dev", ".git", "target", "node_modules", ".jj"].contains(&name.as_str()) {
                    pending.push(path);
                }
                continue;
            }
            if path.extension().is_none_or(|extension| extension != "rs") {
                continue;
            }
            let text = std::fs::read_to_string(&path).unwrap();
            for (line, call) in embedding_calls(&text) {
                if names_dev(&call) {
                    findings.push(format!("{}:{line}: {call}", path.display()));
                }
            }
            // A Cargo build script sits beside its manifest. `src/build.rs` modules do not count.
            let build_script = name == "build.rs" && path.with_file_name("Cargo.toml").is_file();
            if build_script {
                for (index, line) in text.lines().enumerate() {
                    // The rebind marker's own exclusion names `.dev` and reads nothing from it.
                    if line.trim_start().starts_with("//") || line.contains(":(top,exclude).dev") {
                        continue;
                    }
                    if names_dev(line) {
                        findings.push(format!("{}:{}: {line}", path.display(), index + 1));
                    }
                }
            }
        }
    }
    assert!(findings.is_empty(), "{findings:#?}");
}

/// A worktree-remove proof that holds `.dev/pipeline/<scope>/finalize-check.receipt.md`, with its
/// verification record and the receipt body saved as a boundary body.
struct ReceiptProofFixture {
    _temp: tempfile::TempDir,
    common: PathBuf,
    id: String,
    source: ArchivedSource,
    entry: String,
}

const RECEIPT_TEXT: &str =
    "| verification-selection | pass | — | {\"documentation_commands\":[\"echo docs\"]} |\n";

impl ReceiptProofFixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let common = temp.path().canonicalize().unwrap();
        let worktree = common.join("gone-worktree");
        let source = ArchivedSource {
            class: SourceClass::Live,
            path: worktree.join(".dev/pipeline/demo/finalize-check.receipt.md"),
            original_sha256: Some(digest_bytes(RECEIPT_TEXT.as_bytes())),
            original_length: RECEIPT_TEXT.len(),
            content: None,
            archived_sha256: Some(digest_bytes(RECEIPT_TEXT.as_bytes())),
        };
        let archive_set = vec![source.clone()];
        let proof = ArchiveProof {
            schema_version: BOUNDARY_SCHEMA,
            run_id: "run-one".into(),
            source_worktree: worktree.clone(),
            boundary: "worktree-remove".into(),
            plan: worktree.join(".dev/plans/demo.prompt.md"),
            scope: "demo".into(),
            source_set_id: source_set_digest(BOUNDARY_SCHEMA, &archive_set).unwrap(),
            terminal_operation_id: "archive-op".into(),
            prior_proof: None,
            redaction_rule_version: "archive-redaction-v1".into(),
            redaction_scope: "all".into(),
            closure_markers: BTreeMap::new(),
            archive_set,
            to_delete_set: BTreeSet::new(),
            collector_versions: json!({}),
        };
        let bytes = archive_json(&proof.to_value()).unwrap();
        let id = digest_bytes(&bytes);
        let root = archive_root(&common);
        fs::create_dir_all(root.join("proofs")).unwrap();
        fs::create_dir_all(root.join("verified")).unwrap();
        fs::write(root.join("proofs").join(format!("{id}.json")), &bytes).unwrap();
        let reread = read_archive_proof(&common, &id).unwrap();
        fs::write(
            root.join("verified").join(format!("{id}.json")),
            archive_json(&verified_record(&id, &reread)).unwrap(),
        )
        .unwrap();
        let entry = boundary_entry(&worktree, "run-one", "worktree-remove").unwrap();
        Self {
            _temp: temp,
            common,
            id,
            source,
            entry,
        }
    }

    fn save_body(&self, content: &str) {
        publish_boundary_record(
            &self.common,
            &self.entry,
            &boundary_body_id(&self.source).unwrap(),
            "boundary-body",
            json!({"run_id":"run-one","boundary":"worktree-remove","path":self.source.path,
                "original_sha256":self.source.original_sha256,
                "original_length":self.source.original_length,
                "archived_sha256":self.source.archived_sha256,"content":content}),
        )
        .unwrap();
    }
}

#[test]
fn archived_full_receipt_reads_the_saved_body_of_a_verified_worktree_remove_proof() {
    let fixture = ReceiptProofFixture::new();
    fixture.save_body(RECEIPT_TEXT);
    assert_eq!(
        archived_full_receipt(&fixture.common, "run-one", "demo").as_deref(),
        Some(RECEIPT_TEXT)
    );
}

#[test]
fn archived_full_receipt_refuses_what_the_proof_does_not_vouch_for() {
    let fixture = ReceiptProofFixture::new();
    // No saved body.
    assert_eq!(
        archived_full_receipt(&fixture.common, "run-one", "demo"),
        None
    );
    // A body that differs from the recorded digest.
    fixture.save_body("| verification-selection | pass | — | {\"documentation_commands\":[]} |\n");
    assert_eq!(
        archived_full_receipt(&fixture.common, "run-one", "demo"),
        None
    );
    // Another run or another scope.
    let good = ReceiptProofFixture::new();
    good.save_body(RECEIPT_TEXT);
    assert_eq!(archived_full_receipt(&good.common, "run-two", "demo"), None);
    assert_eq!(
        archived_full_receipt(&good.common, "run-one", "other"),
        None
    );
    // A proof that has not been verified, and a revoked one.
    let root = archive_root(&good.common);
    let verified = root.join("verified").join(format!("{}.json", good.id));
    let record = fs::read(&verified).unwrap();
    fs::remove_file(&verified).unwrap();
    assert_eq!(archived_full_receipt(&good.common, "run-one", "demo"), None);
    fs::write(&verified, &record).unwrap();
    assert!(archived_full_receipt(&good.common, "run-one", "demo").is_some());
    fs::create_dir_all(root.join("revoked")).unwrap();
    fs::write(root.join("revoked").join(format!("{}.json", good.id)), "{}").unwrap();
    assert_eq!(archived_full_receipt(&good.common, "run-one", "demo"), None);
}
