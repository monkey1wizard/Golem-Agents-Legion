use super::*;

/// Compose the remote `SpawnConfig` for a route with `sshTarget` + `remoteWorkdir` set.
/// Pure: assumes the caller already rejected `SpecDelivery::CliFlag` and confirmed
/// `entry.is_remote()`. The composed process is literally `ssh`; the actual agent CLI runs
/// on the far end of the held session via `remote_command`/`ssh_args` (see below).
/// `entry.timeout_secs`, when set, overrides `args.timeout_secs` the same way the local
/// path does.
pub fn build_remote_spawn_config(
    entry: &RouteEntry,
    args: &DispatchArgs,
    spec: &str,
) -> SpawnConfig {
    let lease = args
        .receipt_path
        .as_deref()
        .and_then(|path| derive_receipt_rel_path(path, &args.workdir))
        .map(RemoteReceiptLease::new);
    build_remote_spawn_config_with_lease(entry, args, spec, lease.as_ref())
}

pub(super) fn build_remote_spawn_config_with_lease(
    entry: &RouteEntry,
    args: &DispatchArgs,
    spec: &str,
    receipt_lease: Option<&RemoteReceiptLease>,
) -> SpawnConfig {
    let executor_name = &entry.executor;
    let model = &entry.model;
    let remote_workdir = entry.remote_workdir.as_deref().unwrap_or_default();
    let target = entry.ssh_target.as_deref().unwrap_or_default();

    let executor_args = match executors::get_adapter(executor_name) {
        Some(adapter) => {
            let input = executors::AdapterInvocationInput {
                model,
                workdir: Path::new(remote_workdir),
                spec,
                effort: entry.effort.as_deref(),
                mcp_disable_servers: &[],
                timeout_secs: Some(entry.timeout_secs.unwrap_or(args.timeout_secs)),
            };
            if executor_name == "agy" {
                adapter.build_v2_invocation(&input, None).args
            } else {
                adapter.build_invocation(&input).args
            }
        }
        None => vec![],
    };

    let remote_cmd = remote_command_with_receipt_lease(
        remote_workdir,
        executor_name,
        &executor_args,
        receipt_lease,
    );
    let ssh_argv = ssh_args(target, &remote_cmd);

    SpawnConfig {
        executor: "ssh".to_string(),
        executor_args: ssh_argv,
        spec: spec.to_string(),
        workdir: args.workdir.clone(),
        timeout_secs: entry.timeout_secs.unwrap_or(args.timeout_secs),
        task_id: args.task.clone(),
        phase: args.phase.as_str().to_string(),
        actual_model: model.clone(),
        log_dir: args
            .log_dir_override
            .clone()
            .unwrap_or_else(|| SpawnConfig::default_log_dir(&args.workdir)),
        // Receipt verification for remote dispatch happens via an explicit post-run
        // fetch-over-ssh step in `run_dispatch` (the receipt lives on the *remote*
        // filesystem, not locally) — never the local-file check `spawn_executor` runs
        // when `receipt_path` is set. See the remote branch's fetch step.
        receipt_path: None,
        contract_provenance: args.contract_provenance.clone(),
    }
}

/// POSIX single-quote escape: `'` → `'\''`. Wraps `s` in single quotes so it is
/// safe to interpolate into a remote shell command regardless of content.
pub fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r#"'\''"#))
}

/// Compose the remote command: `cd '<workdir>' && '<executor>' '<arg>' …`.
pub fn remote_command(workdir: &str, executor: &str, args: &[String]) -> String {
    let mut cmd = format!("cd {} && {}", shell_quote(workdir), shell_quote(executor));
    for a in args {
        cmd.push(' ');
        cmd.push_str(&shell_quote(a));
    }
    cmd
}

/// Shell prefix that exports the remote TESTER `CARGO_TARGET_DIR` as slot 0 of the plan under
/// the remote workdir. It is absent when the plan scope is refused.
pub(super) fn remote_target_dir_prefix(remote_workdir: &str, prompt: &Path) -> Option<String> {
    let scope = crate::dispatch::plan_scope_from_prompt(prompt).ok()?;
    Some(format!(
        "CARGO_TARGET_DIR={}; export CARGO_TARGET_DIR; ",
        shell_quote(&format!(
            "{}/{}",
            remote_workdir.trim_end_matches('/'),
            crate::dispatch::plan_slot_relative_dir(&scope, 0)
        ))
    ))
}

/// Compose the remote executor command with a same-shell receipt freshness
/// precondition. Keeping invalidation and spawn in one remote shell prevents a
/// second SSH round trip from reopening a stale-receipt window.
pub fn remote_command_with_receipt_freshness(
    workdir: &str,
    executor: &str,
    args: &[String],
    receipt_rel: Option<&str>,
) -> String {
    let lease = receipt_rel.map(RemoteReceiptLease::new);
    remote_command_with_receipt_lease(workdir, executor, args, lease.as_ref())
}

#[derive(Debug)]
pub(super) struct RemoteReceiptLease {
    rel: String,
    pub(super) lock_rel: String,
    pub(super) owner_token: String,
}

impl RemoteReceiptLease {
    pub(super) fn new(rel: impl Into<String>) -> Self {
        let rel = rel.into();
        let lock_rel = format!(
            "{}/{:016x}.lockdir",
            LEASE_ROOT,
            remote_receipt_lock_hash(&rel)
        );
        let sequence = REMOTE_RECEIPT_LEASE_SEQ.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let owner_token = format!("{:x}-{nanos:x}-{sequence:x}", std::process::id());
        Self {
            rel,
            lock_rel,
            owner_token,
        }
    }

    fn owner_rel(&self) -> String {
        format!("{}/owner", self.lock_rel)
    }

    pub(super) fn cleanup_command(&self, workdir: &str) -> String {
        let owner_rel = self.owner_rel();
        format!(
            "cd {wd} && test \"$(cat {owner} 2>/dev/null)\" = {token} && rm -f -- {owner} && rmdir -- {lock}",
            wd = shell_quote(workdir),
            owner = shell_quote(&owner_rel),
            token = shell_quote(&self.owner_token),
            lock = shell_quote(&self.lock_rel),
        )
    }
}

pub(super) fn remote_command_with_receipt_lease(
    workdir: &str,
    executor: &str,
    args: &[String],
    lease: Option<&RemoteReceiptLease>,
) -> String {
    let executor_cmd = remote_command(workdir, executor, args);
    let Some(lease) = lease else {
        return executor_cmd;
    };
    let fail_evidence = format!("{REMOTE_RECEIPT_FRESHNESS_MARKER} lock={}", lease.lock_rel);
    let fail = format!(
        "printf '%s\\n' {} >&2; exit {REMOTE_RECEIPT_FRESHNESS_EXIT}",
        shell_quote(&fail_evidence)
    );
    let Some(parts) = safe_remote_relative_components(&lease.rel) else {
        return fail;
    };
    if parts.starts_with(&[".dev", "pipeline", ".locks"]) {
        return fail;
    }

    let quoted_rel = shell_quote(&lease.rel);
    let mut receipt_checks = remote_link_checks(&parts);
    let managed_receipt = parts.starts_with(&[".dev", "pipeline"])
        && parts.len() > 2
        && parts
            .last()
            .is_some_and(|part| part.ends_with(".receipt.md"));
    if managed_receipt {
        receipt_checks.push(format!("rm -f -- {quoted_rel}"));
    } else {
        receipt_checks.push(format!("test ! -e {quoted_rel}"));
    }
    let freshness = receipt_checks.join(" && ");

    let lock_root = LEASE_ROOT;
    let lock_parts = [".dev", "pipeline", ".locks"];
    let mut lease_checks = remote_link_checks(&lock_parts);
    lease_checks.insert(3, format!("mkdir -p -- {}", shell_quote(lock_root)));
    let lease_precondition = lease_checks.join(" && ");
    let owner_rel = lease.owner_rel();
    let abandon = format!(
        "rm -f -- {owner}; rmdir -- {lock}",
        owner = shell_quote(&owner_rel),
        lock = shell_quote(&lease.lock_rel),
    );
    let acquire = format!(
        "if mkdir -- {lock}; then printf '%s\\n' {token} > {owner} || {{ {abandon}; {fail}; }}; else {fail}; fi",
        lock = shell_quote(&lease.lock_rel),
        token = shell_quote(&lease.owner_token),
        owner = shell_quote(&owner_rel),
    );

    let executor_tail = executor_cmd
        .strip_prefix(&format!("cd {} && ", shell_quote(workdir)))
        .unwrap_or(&executor_cmd);
    format!(
        "cd {wd} && {{ {lease_precondition} || {{ {fail}; }}; }} && {acquire} && {{ {freshness} || {{ {abandon}; {fail}; }}; }} && {executor_tail}",
        wd = shell_quote(workdir),
    )
}

pub(super) fn remote_link_checks(parts: &[&str]) -> Vec<String> {
    let mut checks = Vec::new();
    let mut prefix = String::new();
    for part in parts {
        if !prefix.is_empty() {
            prefix.push('/');
        }
        prefix.push_str(part);
        checks.push(format!("test ! -L {}", shell_quote(&prefix)));
    }
    checks
}

pub(super) fn remote_receipt_lock_hash(rel: &str) -> u64 {
    rel.as_bytes()
        .iter()
        .fold(0xcbf29ce484222325, |hash, byte| {
            (hash ^ u64::from(*byte)).wrapping_mul(0x100000001b3)
        })
}

pub(super) fn safe_remote_relative_components(rel: &str) -> Option<Vec<&str>> {
    let parts: Vec<_> = rel.split('/').collect();
    if parts.is_empty()
        || parts
            .iter()
            .any(|part| part.is_empty() || *part == "." || *part == "..")
    {
        return None;
    }
    Some(parts)
}

/// Compose the full `ssh` argv: `["-o", "BatchMode=yes", "<target>", "<remote_cmd>"]`.
pub fn ssh_args(target: &str, remote_cmd: &str) -> Vec<String> {
    vec![
        "-o".to_string(),
        "BatchMode=yes".to_string(),
        target.to_string(),
        remote_cmd.to_string(),
    ]
}

/// Join a remote workdir with a workdir-relative receipt path (forward-slash, POSIX remote only).
pub fn remote_receipt_path(remote_workdir: &str, rel: &str) -> String {
    format!("{}/{}", remote_workdir.trim_end_matches('/'), rel)
}

/// Compose the remote receipt-fetch command: print the receipt file's bytes to stdout.
pub fn receipt_fetch_command(remote_workdir: &str, rel: &str) -> String {
    let Some(parts) = safe_remote_relative_components(rel) else {
        return "false".to_string();
    };
    let mut checks = remote_link_checks(&parts);
    checks.push(format!("test -f {}", shell_quote(rel)));
    checks.push(format!("cat -- {}", shell_quote(rel)));
    format!(
        "cd {} && {}",
        shell_quote(remote_workdir),
        checks.join(" && ")
    )
}

/// Derive the workdir-relative receipt path from a resolved local receipt path.
/// `None` means `receipt_path` was not under `workdir` — i.e. the caller passed an
/// explicit absolute `--receipt`, which is unsupported on a remote route
/// (`remote-absolute-receipt-unsupported`; the control-node absolute path must never
/// be embedded into the remote spec).
pub fn derive_receipt_rel_path(
    receipt_path: &std::path::Path,
    workdir: &std::path::Path,
) -> Option<String> {
    let rel = match receipt_path.strip_prefix(workdir) {
        Ok(rel) => rel,
        Err(_) if receipt_path.is_absolute() || receipt_path.to_string_lossy().starts_with('/') => {
            return None;
        }
        Err(_) => receipt_path,
    };
    Some(rel.to_string_lossy().replace('\\', "/"))
}

/// Pre-run guard: remote HEAD must equal `expected_head` and the remote tree must be clean.
/// Prints `PARITY_OK` only when both hold; any mismatch or dirty tree leaves no `PARITY_OK` line.
pub fn guard_command(remote_workdir: &str, expected_head: &str) -> String {
    format!(
        "cd {wd} && test \"$(git rev-parse HEAD)\" = {head} && test -z \"$(git status --porcelain)\" && echo PARITY_OK",
        wd = shell_quote(remote_workdir),
        head = shell_quote(expected_head),
    )
}

/// Fetch remote mutations as a binary-safe patch: stage everything, diff cached, then unstage.
/// Leaves the remote tree byte-identical to before the fetch (staging is reset, nothing committed).
pub fn diff_fetch_command(remote_workdir: &str) -> String {
    format!(
        "cd {wd} && git add -A && git diff --cached --binary && git reset -q",
        wd = shell_quote(remote_workdir),
    )
}

/// Destructive remote cleanup: hard-reset + remove untracked files/dirs. Only ever run after a
/// successful local `git apply` of the fetched diff — see `crates/dispatch/src/run.rs` remote branch.
pub fn cleanup_command(remote_workdir: &str) -> String {
    format!(
        "cd {wd} && git reset --hard -q && git clean -fdq",
        wd = shell_quote(remote_workdir),
    )
}
