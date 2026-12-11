use super::*;

/// Sanitizes a plan slug into a filesystem-safe directory component. Letters, digits, `.`, `_`
/// and `-` pass through, everything else becomes `-`, and an empty or all-dot result becomes
/// `unknown-plan`.
pub fn sanitize_scope_component(slug: &str) -> String {
    let sanitized: String = slug
        .chars()
        .map(|c| match c {
            'A'..='Z' | 'a'..='z' | '0'..='9' | '.' | '_' | '-' => c,
            _ => '-',
        })
        .collect();
    let trimmed = sanitized.trim_matches('-');
    if trimmed.is_empty() || trimmed.chars().all(|c| c == '.') {
        "unknown-plan".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Plan scope of a prompt or source plan path: the file name without its `.prompt.md` or `.md`
/// suffix, sanitized. A scope that starts with `.` or is exactly eight digits is refused.
pub fn plan_scope_from_prompt(path: &Path) -> Result<String, String> {
    let slug = path
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| {
            name.strip_suffix(".prompt.md")
                .or_else(|| name.strip_suffix(".md"))
        })
        .filter(|stem| !stem.is_empty())
        .ok_or_else(|| format!("cannot derive a plan scope from '{}'", path.display()))?;
    let scope = sanitize_scope_component(slug);
    if scope.starts_with('.') || (scope.len() == 8 && scope.chars().all(|c| c.is_ascii_digit())) {
        return Err(format!("refused plan scope '{scope}'"));
    }
    Ok(scope)
}

pub(super) const SLOT_TARGET_PATH_LIMIT: usize = 100;
pub(super) const SLOT_POINTER_FILE: &str = "test-slot.current.json";

pub(super) fn slot_directory_name(slot: usize) -> &'static str {
    if slot == 0 {
        "base"
    } else {
        "head"
    }
}

pub(crate) fn plan_slot_relative_dir(scope: &str, slot: usize) -> String {
    format!(
        "{PIPELINE_ROOT}/{scope}/cargo-target-{}",
        slot_directory_name(slot)
    )
}

/// Cargo target directory of one build slot of a plan. Slot 0 is the base build and slot 1 is
/// the head build. The directory lives under the plan pipeline directory while its absolute
/// path stays within the MSVC linker limit. A longer path moves under `temp_root` at a name
/// derived from the normalized workdir and the slot. The workdir is canonicalized and, on
/// Windows, kept in its plain form.
pub fn plan_slot_cargo_target_dir(
    workdir: &Path,
    scope: &str,
    slot: usize,
    temp_root: &Path,
) -> PathBuf {
    use sha2::Digest;
    let root = std::fs::canonicalize(workdir).unwrap_or_else(|_| workdir.to_path_buf());
    #[cfg(windows)]
    let root = PathBuf::from(plain_windows_path_text(&root.to_string_lossy()));
    let preferred = root.join(plan_slot_relative_dir(scope, slot));
    if preferred.as_os_str().to_string_lossy().chars().count() <= SLOT_TARGET_PATH_LIMIT {
        return preferred;
    }
    let digest = format!(
        "{:x}",
        sha2::Sha256::digest(
            format!("{}|{}", root.display(), slot_directory_name(slot)).as_bytes()
        )
    );
    temp_root.join("gal-t").join(&digest[..16])
}

pub(super) fn head_slot_number_from_pointer(workdir: &Path, scope: &str) -> usize {
    std::fs::read(
        workdir
            .join(PIPELINE_ROOT)
            .join(scope)
            .join(SLOT_POINTER_FILE),
    )
    .ok()
    .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
    .and_then(|record| record["slot"].as_u64())
    .filter(|slot| *slot <= 1)
    .map_or(0, |slot| slot as usize)
}

pub(super) fn apply_routed_cargo_target_dir(command: &mut Command, workdir: &Path, prompt: &Path) {
    let Ok(scope) = plan_scope_from_prompt(prompt) else {
        return;
    };
    let slot = head_slot_number_from_pointer(workdir, &scope);
    command.env(
        "CARGO_TARGET_DIR",
        plan_slot_cargo_target_dir(workdir, &scope, slot, &std::env::temp_dir()),
    );
}

pub(super) fn build_command(resolved: &Path, args: &[String]) -> Command {
    #[cfg(target_os = "windows")]
    {
        let resolved = resolved.to_string_lossy().into_owned();
        let lower = resolved.to_ascii_lowercase();
        if lower.ends_with(".cmd") || lower.ends_with(".bat") {
            let mut cmd = Command::new("cmd");
            cmd.arg("/C").arg(&resolved).args(args);
            return cmd;
        }
        if lower.ends_with(".ps1") {
            let mut cmd = Command::new("powershell");
            cmd.args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
                .arg(&resolved)
                .args(args);
            return cmd;
        }
        let mut cmd = Command::new(&resolved);
        cmd.args(args);
        cmd
    }
    #[cfg(not(target_os = "windows"))]
    {
        let mut cmd = Command::new(resolved);
        cmd.args(args);
        cmd
    }
}
