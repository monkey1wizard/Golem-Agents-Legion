use super::*;

pub(in crate::commands) fn recovery_owner_alive(owner: &serde_json::Value) -> bool {
    #[cfg(test)]
    if std::env::var_os("GAL_TEST_RECOVERY_OWNER_ALIVE").is_some() {
        static OBSERVATIONS: std::sync::atomic::AtomicUsize =
            std::sync::atomic::AtomicUsize::new(0);
        return OBSERVATIONS.fetch_add(1, std::sync::atomic::Ordering::SeqCst) > 0;
    }
    let Some(pid) = owner["pid"]
        .as_u64()
        .and_then(|pid| u32::try_from(pid).ok())
        .filter(|pid| *pid != 0)
    else {
        return false;
    };
    recovery_owner_observed_alive(
        owner["process_birth"].as_str(),
        dispatch::dispatch::process_birth_identity(pid).as_deref(),
    )
}

pub(super) fn recovery_owner_observed_alive(
    recorded: Option<&str>,
    observed: Option<&str>,
) -> bool {
    matches!((recorded, observed), (Some(a), Some(b)) if !a.is_empty() && a == b)
}

pub(super) fn process_is_running(pid: u32) -> bool {
    #[cfg(target_os = "linux")]
    {
        Path::new("/proc").join(pid.to_string()).exists()
    }
    #[cfg(target_os = "windows")]
    {
        let _ = pid;
        false
    }
    #[cfg(all(unix, not(target_os = "linux")))]
    {
        let _ = pid;
        false
    }
}

pub(super) fn repo_snapshot(root: &str) -> Result<(String, String), String> {
    let head = std::process::Command::new("git")
        .current_dir(root)
        .args(["rev-parse", "HEAD"])
        .output()
        .map_err(|e| e.to_string())?;
    if !head.status.success() {
        return Err("git rev-parse HEAD failed".into());
    }
    let head = String::from_utf8(head.stdout)
        .map_err(|e| e.to_string())?
        .trim()
        .to_string();
    let diff = std::process::Command::new("git")
        .current_dir(root)
        .args(["diff", "--binary", "HEAD"])
        .output()
        .map_err(|e| e.to_string())?;
    if !diff.status.success() {
        return Err("git diff HEAD failed".into());
    }
    Ok((head, digest(&diff.stdout)))
}

pub(super) fn path_matches(a: &str, b: &str) -> bool {
    let norm = |s: &str| s.replace('\\', "/").trim_start_matches("//?/").to_string();
    norm(a).eq_ignore_ascii_case(&norm(b))
}

pub(super) fn read_grant_stores(plugin: &Path, control: &Path) -> Result<(Value, Value), String> {
    let grant = read_bounded(&plugin.join("ready-grant.json"))
        .map_err(|_| "host-continuation-not-ready: ready grant missing or invalid")?;
    let record = read_bounded(control)
        .map_err(|_| "host-continuation-not-ready: control grant missing or invalid")?;
    Ok((grant, record))
}

pub(super) fn consume_grant(
    plugin: &Path,
    control: &Path,
    expected_worktree: &str,
    expected_prompt_hash: &str,
) -> Result<String, String> {
    let lock_path = control
        .parent()
        .ok_or("grant control path has no parent")?
        .join(".entry-lock");
    let _lock = EntryLock::acquire(lock_path)
        .map_err(|e| format!("host-continuation-not-ready: grant lock unavailable: {e}"))?;
    let (mut grant, mut record) = read_grant_stores(plugin, control)?;
    if grant.get("state").and_then(Value::as_str) != Some("ReadyGrant") {
        return Err("host-continuation-not-ready: grant is stale or already consumed".into());
    }
    let binding = grant
        .get("binding")
        .ok_or("host-continuation-not-ready: grant binding missing")?;
    let rec_worktree = record
        .get("worktree")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let binding_worktree = binding
        .get("worktree")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if !path_matches(rec_worktree, expected_worktree)
        || grant.get("presented_turn_id") != binding.get("turn_id")
        || record.get("binding").is_some_and(|v| v != binding)
        || record.get("turn_id").and_then(Value::as_str).is_none()
        || record.get("nonce_digest").and_then(Value::as_str).is_none()
        || !path_matches(binding_worktree, expected_worktree)
        || record.get("prompt_hash").and_then(Value::as_str) != Some(expected_prompt_hash)
        || binding.get("prompt_hash").and_then(Value::as_str) != Some(expected_prompt_hash)
        || record.get("prompt_hash") != binding.get("prompt_hash")
        || record.get("session_id") != binding.get("session_id")
        || record.get("turn_id") != binding.get("turn_id")
        || record.get("generation") != binding.get("generation")
        || record.get("handler_digest") != binding.get("handler_digest")
        || grant
            .get("expires")
            .and_then(Value::as_u64)
            .is_none_or(|t| {
                t < SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs()
            })
    {
        return Err("host-continuation-not-ready: grant binding mismatch or expiry".into());
    }
    let activation = digest(&serde_json::to_vec(&record).map_err(|e| e.to_string())?);
    grant["state"] = json!("Consumed");
    atomic_write(
        &plugin.join("ready-grant.json"),
        &serde_json::to_vec(&grant).map_err(|e| e.to_string())?,
    )
    .map_err(|e| format!("grant consumption failed: {e}"))?;
    record["state"] = json!("Consumed");
    atomic_write(
        control,
        &serde_json::to_vec(&record).map_err(|e| e.to_string())?,
    )
    .map_err(|e| format!("grant control consumption failed: {e}"))?;
    Ok(activation)
}
