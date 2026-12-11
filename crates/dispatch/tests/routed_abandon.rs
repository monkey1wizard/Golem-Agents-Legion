use std::path::{Path, PathBuf};

fn exited_child_pid() -> u32 {
    #[cfg(windows)]
    let mut child = std::process::Command::new("cmd")
        .args(["/C", "exit 0"])
        .spawn()
        .unwrap();
    #[cfg(not(windows))]
    let mut child = std::process::Command::new("sh")
        .args(["-c", "exit 0"])
        .spawn()
        .unwrap();
    let pid = child.id();
    let _ = child.wait().unwrap();
    pid
}

fn sha256_path(path: &Path) -> u64 {
    let rendered = path.to_string_lossy();
    #[cfg(windows)]
    let rendered = rendered.to_ascii_lowercase();
    #[cfg(not(windows))]
    let rendered = rendered.into_owned();
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in rendered.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

fn setup_scope(root: &Path, scope: &str, task: &str) -> (PathBuf, PathBuf) {
    let plans = root.join(".dev/plans");
    std::fs::create_dir_all(&plans).unwrap();
    let prompt = plans.join(format!("{scope}.prompt.md"));
    std::fs::write(&prompt, format!("# Prompt\n- [ ] {task} — test\n")).unwrap();
    let task_dir = root.join(".dev/pipeline").join(scope).join(task);
    std::fs::create_dir_all(&task_dir).unwrap();
    (prompt, task_dir)
}

fn write_routed_log(
    dir: &Path,
    name: &str,
    token: &str,
    task: &str,
    phase: &str,
    terminal: &str,
) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(
        &path,
        format!(
            "GAL-DISPATCH-LOG v1\ntimestamp_start: 2026-12-07T00:00:00Z\nattempt_id:       {token}\nexecutor:        claude\nphase:           {phase}\ntask_id:         {task}\nterminal_state:  {terminal}\n---STDOUT---\n\n"
        ),
    )
    .unwrap();
    path
}

fn write_prompt_lease(
    root: &Path,
    prompt: &Path,
    receipt: &Path,
    token: &str,
    pid: u32,
) -> PathBuf {
    let canonical_root = std::fs::canonicalize(root).unwrap();
    let canonical_prompt = std::fs::canonicalize(prompt).unwrap();
    let dir = canonical_root.join(".dev/pipeline/.locks/prompt-writers");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(format!("{:016x}.lock", sha256_path(&canonical_prompt)));
    // Use dispatch's acquire_prompt_writer_lease to guarantee exact lock hash match, then adjust PID/owner_token.
    let mut lease =
        dispatch::dispatch::acquire_prompt_writer_lease(root, prompt, Some(receipt), token)
            .unwrap();
    lease.retain();
    drop(lease);
    // Find the created lock file in prompt-writers/ and rewrite dispatcher_pid & start_identity.
    let actual_path = std::fs::read_dir(&dir)
        .unwrap()
        .filter_map(|e| e.ok().map(|x| x.path()))
        .find(|p| {
            std::fs::read_to_string(p).is_ok_and(|s| s.contains(&format!("owner_token={token}")))
        })
        .unwrap_or(path);
    let body = format!(
        "owner_token={token}\nprompt={}\nworkdir={}\nreceipt={}\ndispatcher_pid={pid}\nstart_identity={pid}:2026-12-07T00:00:00Z\n",
        canonical_prompt.display(),
        canonical_root.display(),
        receipt.display()
    );
    std::fs::write(&actual_path, body).unwrap();
    actual_path
}

fn tid(n: u8) -> String {
    format!("T-{n:02}")
}

#[test]
fn routed_abandon_incident_replay_and_multi_token_cleanup() {
    let tmp = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(tmp.path()).unwrap();
    let t1 = tid(1);
    let (prompt, task_dir) = setup_scope(&root, "fixture", &t1);
    let pid_a = exited_child_pid();
    let pid_b = exited_child_pid();
    let token_a = format!("{pid_a}-1000001");
    let token_b = format!("{pid_b}-1000002");

    let log_a = write_routed_log(
        &task_dir,
        &format!("001-{t1}-implement-claude.log"),
        &token_a,
        &t1,
        "implement",
        "started",
    );
    let receipt_a = task_dir.join(format!("{t1}-implement.receipt.md"));
    let receipt_lock_a = root
        .join(".dev/pipeline/.locks")
        .join(format!("{:016x}.lock", sha256_path(&receipt_a)));
    std::fs::create_dir_all(receipt_lock_a.parent().unwrap()).unwrap();
    std::fs::write(
        &receipt_lock_a,
        format!("receipt={}\nowner_token={token_a}\n", receipt_a.display()),
    )
    .unwrap();
    // Create prompt lease owned by token B.
    let receipt_b = task_dir.join(format!("{t1}-test.receipt.md"));
    let prompt_lock = write_prompt_lease(&root, &prompt, &receipt_b, &token_b, pid_b);

    // Planning A touches nothing on disk, keeps B's prompt lease, and names B.
    let plan_a =
        dispatch::run::plan_routed_abandon(&root, &prompt, "fixture", &t1, "implement", &token_a)
            .unwrap();
    assert!(plan_a.log.is_some());
    assert!(plan_a.prompt_lease.is_none());
    assert_eq!(plan_a.receipt_leases.len(), 1);
    assert_eq!(
        plan_a.other_prompt_lease_owner.as_deref(),
        Some(token_b.as_str())
    );
    assert!(!task_dir.join("routed-recovery").exists());

    let audit_a = dispatch::run::write_routed_abandon_audit(&plan_a, None).unwrap();
    dispatch::run::execute_routed_abandon(&plan_a, &audit_a).unwrap();
    assert!(!receipt_lock_a.exists());
    assert!(prompt_lock.exists());
    let log_text = std::fs::read_to_string(&log_a).unwrap();
    assert!(
        log_text.contains("terminal_state:  abandoned"),
        "{log_text}"
    );
    assert!(
        log_text.contains("prior_terminal_state: started"),
        "{log_text}"
    );

    // Repeated recovery for token A must refuse because terminal_state is now abandoned.
    assert!(dispatch::run::plan_routed_abandon(
        &root,
        &prompt,
        "fixture",
        &t1,
        "implement",
        &token_a
    )
    .is_err());

    // Now recover lease-only token B (no log anywhere in scope).
    let plan_b =
        dispatch::run::plan_routed_abandon(&root, &prompt, "fixture", &t1, "test", &token_b)
            .unwrap();
    assert!(plan_b.log.is_none());
    assert!(plan_b.prompt_lease.is_some());
    let audit_b = dispatch::run::write_routed_abandon_audit(&plan_b, None).unwrap();
    dispatch::run::execute_routed_abandon(&plan_b, &audit_b).unwrap();
    assert!(!prompt_lock.exists());
}

#[test]
fn routed_abandon_refusals_leave_logs_and_leases_unchanged() {
    let tmp = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(tmp.path()).unwrap();
    let t1 = tid(1);
    let t2 = tid(2);
    let (prompt, task_dir) = setup_scope(&root, "refuse", &t1);
    let dead_pid = exited_child_pid();

    // 1. Live dispatcher PID is refused.
    let live_token = format!("{}-2000001", std::process::id());
    write_routed_log(
        &task_dir,
        "001-live.log",
        &live_token,
        &t1,
        "implement",
        "started",
    );
    assert!(dispatch::run::plan_routed_abandon(
        &root,
        &prompt,
        "refuse",
        &t1,
        "implement",
        &live_token
    )
    .is_err());

    // 2. Non-started terminal states are refused.
    for state in ["completed", "timeout-midrun", "abandoned"] {
        let tok = format!("{dead_pid}-2000002");
        let log = write_routed_log(
            &task_dir,
            &format!("002-{state}.log"),
            &tok,
            &t1,
            "implement",
            state,
        );
        assert!(dispatch::run::plan_routed_abandon(
            &root,
            &prompt,
            "refuse",
            &t1,
            "implement",
            &tok
        )
        .is_err());
        std::fs::remove_file(log).unwrap();
    }

    // 3. Mismatched task or phase is refused.
    let tok_mm = format!("{dead_pid}-2000003");
    let log_mm = write_routed_log(
        &task_dir,
        "003-mm.log",
        &tok_mm,
        &t1,
        "implement",
        "started",
    );
    assert!(dispatch::run::plan_routed_abandon(
        &root,
        &prompt,
        "refuse",
        &t2,
        "implement",
        &tok_mm
    )
    .is_err());
    assert!(
        dispatch::run::plan_routed_abandon(&root, &prompt, "refuse", &t1, "test", &tok_mm).is_err()
    );
    std::fs::remove_file(log_mm).unwrap();

    // 4. Duplicate log for same token is refused.
    let tok_dup = format!("{dead_pid}-2000004");
    let d1 = write_routed_log(
        &task_dir,
        "004-a.log",
        &tok_dup,
        &t1,
        "implement",
        "started",
    );
    let d2 = write_routed_log(
        &task_dir,
        "004-b.log",
        &tok_dup,
        &t1,
        "implement",
        "started",
    );
    assert!(dispatch::run::plan_routed_abandon(
        &root,
        &prompt,
        "refuse",
        &t1,
        "implement",
        &tok_dup
    )
    .is_err());
    std::fs::remove_file(d1).unwrap();
    std::fs::remove_file(d2).unwrap();

    // 5. Same-token prompt-writer lease with mismatched dispatcher_pid is refused.
    let tok_pid = format!("{dead_pid}-2000005");
    let receipt = task_dir.join(format!("{t1}-implement.receipt.md"));
    let plock = write_prompt_lease(&root, &prompt, &receipt, &tok_pid, dead_pid + 1);
    assert!(dispatch::run::plan_routed_abandon(
        &root,
        &prompt,
        "refuse",
        &t1,
        "implement",
        &tok_pid
    )
    .is_err());
    std::fs::remove_file(plock).unwrap();

    // 6. Coordinator or revision lock in scope refuses.
    let tok_coord = format!("{dead_pid}-2000006");
    let log_coord = write_routed_log(
        &task_dir,
        "006-coord.log",
        &tok_coord,
        &t1,
        "implement",
        "started",
    );
    let coord = root.join(".dev/pipeline/refuse/coordinator.json");
    std::fs::write(&coord, "{}").unwrap();
    assert!(dispatch::run::plan_routed_abandon(
        &root,
        &prompt,
        "refuse",
        &t1,
        "implement",
        &tok_coord
    )
    .is_err());
    std::fs::remove_file(coord).unwrap();
    std::fs::remove_file(log_coord).unwrap();
}

fn write_receipt_lease(root: &Path, receipt: &Path, token: &str) -> PathBuf {
    let dir = root.join(".dev/pipeline/.locks");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(format!("{:016x}.lock", sha256_path(receipt)));
    std::fs::write(
        &path,
        format!("receipt={}\nowner_token={token}\n", receipt.display()),
    )
    .unwrap();
    path
}

/// Byte snapshots of the files a refused recovery must not touch. `None`
/// records a path that did not exist.
struct Unchanged {
    paths: Vec<PathBuf>,
    before: Vec<Option<Vec<u8>>>,
    recovery_dirs: Vec<PathBuf>,
    expected: String,
}

impl Unchanged {
    fn capture(paths: &[&Path], task_dirs: &[&Path]) -> Self {
        let paths: Vec<PathBuf> = paths.iter().map(|p| p.to_path_buf()).collect();
        let before = paths.iter().map(|p| std::fs::read(p).ok()).collect();
        let recovery_dirs = task_dirs
            .iter()
            .map(|d| d.join("routed-recovery"))
            .collect();
        Self {
            paths,
            before,
            recovery_dirs,
            expected: String::new(),
        }
    }

    /// The refusal message must contain `expected`, so a refusal for an
    /// unrelated reason does not pass the test.
    fn expecting(mut self, expected: &str) -> Self {
        self.expected = expected.to_owned();
        self
    }

    fn assert_refused<T: std::fmt::Debug>(
        &self,
        result: Result<T, dispatch::run::RoutedAbandonError>,
    ) {
        match &result {
            Err(dispatch::run::RoutedAbandonError::Refused(message)) => {
                assert!(message.contains(&self.expected), "{message}");
            }
            other => panic!("expected refusal '{}', got {other:?}", self.expected),
        }
        let after: Vec<Option<Vec<u8>>> =
            self.paths.iter().map(|p| std::fs::read(p).ok()).collect();
        assert_eq!(after, self.before, "{:?}", self.paths);
        for dir in &self.recovery_dirs {
            assert!(!dir.exists(), "{}", dir.display());
        }
    }
}

struct RefusalScope {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    prompt: PathBuf,
    task_dir: PathBuf,
    t1: String,
    dead_pid: u32,
}

fn refusal_scope(scope: &str) -> RefusalScope {
    let tmp = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(tmp.path()).unwrap();
    let t1 = tid(1);
    let (prompt, task_dir) = setup_scope(&root, scope, &t1);
    RefusalScope {
        _tmp: tmp,
        root,
        prompt,
        task_dir,
        t1,
        dead_pid: exited_child_pid(),
    }
}

#[test]
fn routed_abandon_refuses_non_started_log_and_keeps_files() {
    let s = refusal_scope("states");
    for (index, state) in ["completed", "timeout-midrun", "abandoned"]
        .into_iter()
        .enumerate()
    {
        let token = format!("{}-30000{index}", s.dead_pid);
        let log = write_routed_log(
            &s.task_dir,
            &format!("00{index}-{state}.log"),
            &token,
            &s.t1,
            "implement",
            state,
        );
        let receipt = s
            .task_dir
            .join(format!("{}-implement-{index}.receipt.md", s.t1));
        let lease = write_receipt_lease(&s.root, &receipt, &token);
        let guard = Unchanged::capture(&[&log, &lease], &[&s.task_dir])
            .expecting("terminal_state is not started");
        guard.assert_refused(dispatch::run::plan_routed_abandon(
            &s.root,
            &s.prompt,
            "states",
            &s.t1,
            "implement",
            &token,
        ));
    }
}

#[test]
fn routed_abandon_refuses_duplicate_token_logs_and_keeps_files() {
    let s = refusal_scope("dup");
    let t2 = tid(2);
    let other_task_dir = s.root.join(".dev/pipeline/dup").join(&t2);
    std::fs::create_dir_all(&other_task_dir).unwrap();
    let token = format!("{}-300100", s.dead_pid);
    let first = write_routed_log(
        &s.task_dir,
        "001-a.log",
        &token,
        &s.t1,
        "implement",
        "started",
    );
    let second = write_routed_log(
        &other_task_dir,
        "001-b.log",
        &token,
        &s.t1,
        "implement",
        "started",
    );
    let receipt = s.task_dir.join(format!("{}-implement.receipt.md", s.t1));
    let lease = write_receipt_lease(&s.root, &receipt, &token);
    let guard = Unchanged::capture(&[&first, &second, &lease], &[&s.task_dir, &other_task_dir])
        .expecting("multiple logs share");
    guard.assert_refused(dispatch::run::plan_routed_abandon(
        &s.root,
        &s.prompt,
        "dup",
        &s.t1,
        "implement",
        &token,
    ));
}

#[test]
fn routed_abandon_refuses_task_or_phase_mismatch_and_keeps_files() {
    let s = refusal_scope("mismatch");
    let token = format!("{}-300200", s.dead_pid);
    let log = write_routed_log(
        &s.task_dir,
        "001-mm.log",
        &token,
        &s.t1,
        "implement",
        "started",
    );
    let receipt = s.task_dir.join(format!("{}-implement.receipt.md", s.t1));
    let lease = write_receipt_lease(&s.root, &receipt, &token);
    let guard = Unchanged::capture(&[&log, &lease], &[&s.task_dir])
        .expecting("task_id or phase does not match");
    guard.assert_refused(dispatch::run::plan_routed_abandon(
        &s.root,
        &s.prompt,
        "mismatch",
        &tid(2),
        "implement",
        &token,
    ));
    guard.assert_refused(dispatch::run::plan_routed_abandon(
        &s.root, &s.prompt, "mismatch", &s.t1, "test", &token,
    ));
}

#[test]
fn routed_abandon_refuses_leases_outside_scope_without_log() {
    let s = refusal_scope("inside");
    let foreign_dir = s.root.join(".dev/pipeline/foreign").join(&s.t1);
    std::fs::create_dir_all(&foreign_dir).unwrap();
    let foreign_receipt = foreign_dir.join(format!("{}-implement.receipt.md", s.t1));

    // No artifact at all for the token.
    let token = format!("{}-300300", s.dead_pid);
    let guard = Unchanged::capture(&[], &[&s.task_dir]).expecting("no started log or scope lease");
    guard.assert_refused(dispatch::run::plan_routed_abandon(
        &s.root,
        &s.prompt,
        "inside",
        &s.t1,
        "implement",
        &token,
    ));

    // A receipt lease of this token that targets another scope.
    let lease = write_receipt_lease(&s.root, &foreign_receipt, &token);
    let guard =
        Unchanged::capture(&[&lease], &[&s.task_dir, &foreign_dir]).expecting("outside plan scope");
    guard.assert_refused(dispatch::run::plan_routed_abandon(
        &s.root,
        &s.prompt,
        "inside",
        &s.t1,
        "implement",
        &token,
    ));
    std::fs::remove_file(&lease).unwrap();

    // A prompt-writer lease of this token whose receipt is in another scope.
    let plock = write_prompt_lease(&s.root, &s.prompt, &foreign_receipt, &token, s.dead_pid);
    let guard = Unchanged::capture(&[&plock], &[&s.task_dir, &foreign_dir])
        .expecting("outside this plan scope");
    guard.assert_refused(dispatch::run::plan_routed_abandon(
        &s.root,
        &s.prompt,
        "inside",
        &s.t1,
        "implement",
        &token,
    ));
}

#[test]
fn routed_abandon_refuses_running_dispatcher_and_keeps_files() {
    // The planner checks the pid without a birth record, so a running pid is
    // reported as unknown ownership. Both states refuse through one branch.
    let s = refusal_scope("live");
    let token = format!("{}-300400", std::process::id());
    let log = write_routed_log(
        &s.task_dir,
        "001-live.log",
        &token,
        &s.t1,
        "implement",
        "started",
    );
    let receipt = s.task_dir.join(format!("{}-implement.receipt.md", s.t1));
    let lease = write_receipt_lease(&s.root, &receipt, &token);
    let plock = write_prompt_lease(&s.root, &s.prompt, &receipt, &token, std::process::id());
    let guard = Unchanged::capture(&[&log, &lease, &plock], &[&s.task_dir])
        .expecting("still running or ownership is unknown");
    guard.assert_refused(dispatch::run::plan_routed_abandon(
        &s.root,
        &s.prompt,
        "live",
        &s.t1,
        "implement",
        &token,
    ));
}

#[test]
fn routed_abandon_refuses_prompt_lease_with_other_pid_and_keeps_files() {
    let s = refusal_scope("pid");
    let token = format!("{}-300500", s.dead_pid);
    let log = write_routed_log(
        &s.task_dir,
        "001-pid.log",
        &token,
        &s.t1,
        "implement",
        "started",
    );
    let receipt = s.task_dir.join(format!("{}-implement.receipt.md", s.t1));
    let lease = write_receipt_lease(&s.root, &receipt, &token);

    // dispatcher_pid and start_identity both name another pid.
    let plock = write_prompt_lease(&s.root, &s.prompt, &receipt, &token, s.dead_pid + 1);
    let guard = Unchanged::capture(&[&log, &lease, &plock], &[&s.task_dir])
        .expecting("dispatcher_pid or start_identity does not match");
    guard.assert_refused(dispatch::run::plan_routed_abandon(
        &s.root,
        &s.prompt,
        "pid",
        &s.t1,
        "implement",
        &token,
    ));

    // dispatcher_pid matches but start_identity names another pid.
    let text = std::fs::read_to_string(&plock).unwrap().replace(
        &format!("dispatcher_pid={}", s.dead_pid + 1),
        &format!("dispatcher_pid={}", s.dead_pid),
    );
    std::fs::write(&plock, text).unwrap();
    let guard = Unchanged::capture(&[&log, &lease, &plock], &[&s.task_dir])
        .expecting("dispatcher_pid or start_identity does not match");
    guard.assert_refused(dispatch::run::plan_routed_abandon(
        &s.root,
        &s.prompt,
        "pid",
        &s.t1,
        "implement",
        &token,
    ));
}

#[test]
fn routed_abandon_refuses_malformed_leases_and_keeps_files() {
    let s = refusal_scope("malformed");
    let token = format!("{}-300600", s.dead_pid);
    let log = write_routed_log(
        &s.task_dir,
        "001-mf.log",
        &token,
        &s.t1,
        "implement",
        "started",
    );
    let receipt = s.task_dir.join(format!("{}-implement.receipt.md", s.t1));

    // A receipt lease with an unknown key.
    let lease = write_receipt_lease(&s.root, &receipt, &token);
    std::fs::write(
        &lease,
        format!(
            "receipt={}\nowner_token={token}\nextra=1\n",
            receipt.display()
        ),
    )
    .unwrap();
    let guard = Unchanged::capture(&[&log, &lease], &[&s.task_dir]).expecting("is malformed");
    guard.assert_refused(dispatch::run::plan_routed_abandon(
        &s.root,
        &s.prompt,
        "malformed",
        &s.t1,
        "implement",
        &token,
    ));
    std::fs::remove_file(&lease).unwrap();

    // A prompt-writer lease that is not a key=value record.
    let plock = write_prompt_lease(&s.root, &s.prompt, &receipt, &token, s.dead_pid);
    std::fs::write(&plock, "not a lease\n").unwrap();
    let guard = Unchanged::capture(&[&log, &plock], &[&s.task_dir])
        .expecting("prompt writer lease is malformed");
    guard.assert_refused(dispatch::run::plan_routed_abandon(
        &s.root,
        &s.prompt,
        "malformed",
        &s.t1,
        "implement",
        &token,
    ));
}

/// Create a directory link at `link` that points to `target`. Windows uses a
/// junction, which needs no symlink privilege.
fn link_dir(target: &Path, link: &Path) {
    #[cfg(windows)]
    {
        let status = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .stdout(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(status.success(), "mklink /J failed");
    }
    #[cfg(not(windows))]
    std::os::unix::fs::symlink(target, link).unwrap();
}

#[test]
fn routed_abandon_refuses_linked_lease_root_and_keeps_files() {
    let s = refusal_scope("linked");
    let token = format!("{}-300700", s.dead_pid);
    let log = write_routed_log(
        &s.task_dir,
        "001-ln.log",
        &token,
        &s.t1,
        "implement",
        "started",
    );
    let receipt = s.task_dir.join(format!("{}-implement.receipt.md", s.t1));

    // The lease root is a link to a directory outside the pipeline tree.
    let real_locks = s.root.join("real-locks");
    std::fs::create_dir_all(&real_locks).unwrap();
    let real_lease = real_locks.join(format!("{:016x}.lock", sha256_path(&receipt)));
    std::fs::write(
        &real_lease,
        format!("receipt={}\nowner_token={token}\n", receipt.display()),
    )
    .unwrap();
    link_dir(&real_locks, &s.root.join(".dev/pipeline/.locks"));
    let guard = Unchanged::capture(&[&log, &real_lease], &[&s.task_dir])
        .expecting("symlink or reparse point");
    guard.assert_refused(dispatch::run::plan_routed_abandon(
        &s.root,
        &s.prompt,
        "linked",
        &s.t1,
        "implement",
        &token,
    ));
}

#[cfg(unix)]
#[test]
fn routed_abandon_refuses_linked_lease_file_and_keeps_files() {
    let s = refusal_scope("linkedfile");
    let token = format!("{}-300800", s.dead_pid);
    let log = write_routed_log(
        &s.task_dir,
        "001-lf.log",
        &token,
        &s.t1,
        "implement",
        "started",
    );
    let receipt = s.task_dir.join(format!("{}-implement.receipt.md", s.t1));
    let target = s.root.join("lease-target");
    std::fs::write(
        &target,
        format!("receipt={}\nowner_token={token}\n", receipt.display()),
    )
    .unwrap();
    let locks = s.root.join(".dev/pipeline/.locks");
    std::fs::create_dir_all(&locks).unwrap();
    let link = locks.join(format!("{:016x}.lock", sha256_path(&receipt)));
    std::os::unix::fs::symlink(&target, &link).unwrap();
    let guard =
        Unchanged::capture(&[&log, &target], &[&s.task_dir]).expecting("symlink or reparse point");
    guard.assert_refused(dispatch::run::plan_routed_abandon(
        &s.root,
        &s.prompt,
        "linkedfile",
        &s.t1,
        "implement",
        &token,
    ));
    assert!(std::fs::symlink_metadata(&link)
        .unwrap()
        .file_type()
        .is_symlink());
}

#[test]
fn routed_abandon_refuses_coordinator_files_and_keeps_files() {
    let s = refusal_scope("coord");
    let token = format!("{}-300900", s.dead_pid);
    let log = write_routed_log(
        &s.task_dir,
        "001-co.log",
        &token,
        &s.t1,
        "implement",
        "started",
    );
    let receipt = s.task_dir.join(format!("{}-implement.receipt.md", s.t1));
    let lease = write_receipt_lease(&s.root, &receipt, &token);
    let plock = write_prompt_lease(&s.root, &s.prompt, &receipt, &token, s.dead_pid);
    for forbidden in ["coordinator.json", ".coordinator-revision-lock"] {
        let marker = s.root.join(".dev/pipeline/coord").join(forbidden);
        std::fs::write(&marker, "{}").unwrap();
        let guard = Unchanged::capture(&[&log, &lease, &plock, &marker], &[&s.task_dir])
            .expecting("exists in scope");
        guard.assert_refused(dispatch::run::plan_routed_abandon(
            &s.root,
            &s.prompt,
            "coord",
            &s.t1,
            "implement",
            &token,
        ));
        std::fs::remove_file(&marker).unwrap();
    }
}
