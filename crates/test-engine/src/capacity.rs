//! Per-run unit capacity of `gal test-run`, from the logical CPU count and the optional
//! `testRun` object of the machine config file.

use std::path::{Path, PathBuf};

/// Memory that the automatic memory budget grants to each CPU slot, in MiB.
const MEMORY_MIB_PER_SLOT: u64 = 512;

/// The `testRun` object of the machine config. An absent field takes the automatic value.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TestRunConfig {
    pub unit_capacity: Option<u64>,
    pub memory_mib: Option<u64>,
}

/// The capacity of one run and where each of its two values came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TestRunCapacity {
    pub cpu: u64,
    pub cpu_source: &'static str,
    pub memory_mib: u64,
    pub memory_source: &'static str,
}

/// CPU slots and memory budget of one run. A configured value wins. Without one, the CPU slots
/// are a third of the logical CPUs but never fewer than `min(cpus, 3)`, an unknown CPU count gives
/// one slot, and the memory budget is large enough that memory does not limit the slots.
pub fn test_run_unit_capacity(cpus: Option<usize>, config: TestRunConfig) -> TestRunCapacity {
    let source = |value: Option<u64>| if value.is_some() { "config" } else { "auto" };
    let cpu = config
        .unit_capacity
        .unwrap_or_else(|| cpus.map_or(1, |n| n.min(3).max(n / 3)) as u64);
    TestRunCapacity {
        cpu,
        cpu_source: source(config.unit_capacity),
        memory_mib: config
            .memory_mib
            .unwrap_or_else(|| cpu.saturating_mul(MEMORY_MIB_PER_SLOT)),
        memory_source: source(config.memory_mib),
    }
}

fn test_run_json_type(value: &serde_json::Value) -> &'static str {
    match value {
        serde_json::Value::Null => "null",
        serde_json::Value::Bool(_) => "boolean",
        serde_json::Value::Number(_) => "number",
        serde_json::Value::String(_) => "string",
        serde_json::Value::Array(_) => "array",
        serde_json::Value::Object(_) => "object",
    }
}

fn read_test_run_field(
    object: &serde_json::Map<String, serde_json::Value>,
    key: &str,
) -> Result<Option<u64>, String> {
    let Some(value) = object.get(key) else {
        return Ok(None);
    };
    match value.as_u64() {
        Some(number) if number > 0 => Ok(Some(number)),
        _ => Err(format!(
            "testRun.{key} must be a positive integer, got {value}"
        )),
    }
}

/// Parse the `testRun` key out of a parsed `config.json` root.
pub fn parse_test_run_config(root: &serde_json::Value) -> Result<TestRunConfig, String> {
    let Some(root_object) = root.as_object() else {
        return Err(format!(
            "config.json root must be a JSON object, got {}",
            test_run_json_type(root)
        ));
    };
    let Some(section) = root_object.get("testRun") else {
        return Ok(TestRunConfig::default());
    };
    let Some(object) = section.as_object() else {
        return Err(format!("testRun must be a JSON object, got {section}"));
    };
    for (key, value) in object {
        if !matches!(key.as_str(), "unitCapacity" | "memoryMib") {
            return Err(format!(
                "testRun.{key} is not a recognised field, got {value}"
            ));
        }
    }
    Ok(TestRunConfig {
        unit_capacity: read_test_run_field(object, "unitCapacity")?,
        memory_mib: read_test_run_field(object, "memoryMib")?,
    })
}

/// Load the `testRun` configuration from `path`. A missing file gives the defaults.
pub fn load_test_run_config_from(path: &Path) -> Result<TestRunConfig, String> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(TestRunConfig::default());
        }
        Err(error) => return Err(format!("cannot read {}: {error}", path.display())),
    };
    let root: serde_json::Value = serde_json::from_str(&text)
        .map_err(|error| format!("{} is not valid JSON: {error}", path.display()))?;
    parse_test_run_config(&root).map_err(|error| format!("{}: {error}", path.display()))
}

/// Load the `testRun` configuration from the machine config file.
pub fn load_test_run_config() -> Result<TestRunConfig, String> {
    match gal_foundation::paths::machine_config_path() {
        Some(path) => load_test_run_config_from(&path),
        None => Ok(TestRunConfig::default()),
    }
}

/// Environment variable that names a dedicated capacity directory. The engine sets it for every
/// unit it starts, because that unit already holds one machine slot and a nested `gal test-run`
/// that waited for the machine slots could never finish.
pub const CAPACITY_DIR_ENV: &str = "GAL_TEST_RUN_CAPACITY_DIR";

/// Directory name of the machine-wide slot locks below the GAL state root.
const MACHINE_CAPACITY_DIR: &str = "test-run-capacity";

/// Where the slot locks of one run live, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapacityScope {
    pub dir: PathBuf,
    pub scope: &'static str,
    pub reason: &'static str,
    /// The capacity of this run. See `CapacityScope::machine_capacity_frozen`.
    frozen: std::sync::OnceLock<Result<TestRunCapacity, String>>,
}

impl CapacityScope {
    /// Slot locks private to one engine scope directory.
    pub fn machine_capacity_worktree(scope_dir: &Path, reason: &'static str) -> Self {
        Self {
            dir: scope_dir.to_path_buf(),
            scope: "worktree",
            reason,
            frozen: std::sync::OnceLock::new(),
        }
    }

    /// The capacity of this run, sized once from the machine config and the CPU count by `load`
    /// on the first call. The first result, an error included, is the frozen value for the rest of
    /// the run, so a config edit or a malformed config found later changes nothing. The entry
    /// creates one scope per run, and no scope outlives its run.
    pub fn machine_capacity_frozen(
        &self,
        load: impl FnOnce() -> Result<TestRunConfig, String>,
    ) -> Result<TestRunCapacity, String> {
        self.frozen
            .get_or_init(|| {
                let config = load()?;
                let cpus = std::thread::available_parallelism()
                    .ok()
                    .map(std::num::NonZeroUsize::get);
                Ok(test_run_unit_capacity(cpus, config))
            })
            .clone()
    }
}

/// Number of slot locks: the CPU slots, unless the memory budget allows fewer.
pub fn machine_capacity_slots(capacity: TestRunCapacity) -> u64 {
    capacity
        .cpu
        .min(capacity.memory_mib / MEMORY_MIB_PER_SLOT)
        .max(1)
}

/// Lock file of one slot.
pub fn machine_capacity_slot_path(dir: &Path, slot: u64) -> PathBuf {
    dir.join(format!("test-run-slot-{slot}.lock"))
}

fn machine_capacity_writable(dir: &Path) -> bool {
    std::fs::create_dir_all(dir).is_ok()
        && std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(machine_capacity_slot_path(dir, 0))
            .is_ok()
}

/// Picks the capacity directory of one run. A dedicated root from the outer run wins and gives
/// each nested scope its own directory. Otherwise every run on the machine shares the directory
/// below `state_root`. A missing or unwritable state root falls back to the scope directory.
pub fn machine_capacity_resolve(
    dedicated_root: Option<&Path>,
    state_root: Option<&Path>,
    scope_dir: &Path,
) -> CapacityScope {
    if let Some(root) = dedicated_root {
        use sha2::{Digest, Sha256};
        let digest = Sha256::digest(scope_dir.to_string_lossy().as_bytes());
        let name: String = digest.iter().take(8).map(|b| format!("{b:02x}")).collect();
        let dir = root.join(name);
        if machine_capacity_writable(&dir) {
            return CapacityScope {
                dir,
                scope: "nested",
                reason: "outer-run",
                frozen: std::sync::OnceLock::new(),
            };
        }
        return CapacityScope::machine_capacity_worktree(scope_dir, "nested-dir-unwritable");
    }
    let Some(state_root) = state_root else {
        return CapacityScope::machine_capacity_worktree(scope_dir, "no-state-root");
    };
    let dir = state_root.join(MACHINE_CAPACITY_DIR);
    if machine_capacity_writable(&dir) {
        CapacityScope {
            dir,
            scope: "machine",
            reason: "default",
            frozen: std::sync::OnceLock::new(),
        }
    } else {
        CapacityScope::machine_capacity_worktree(scope_dir, "state-root-unwritable")
    }
}

/// The capacity directory of this process, read from the environment and the user home once at
/// the `gal test-run` entry.
pub fn machine_capacity_scope(scope_dir: &Path) -> CapacityScope {
    let dedicated = std::env::var_os(CAPACITY_DIR_ENV)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from);
    machine_capacity_resolve(
        dedicated.as_deref(),
        gal_foundation::paths::gal_state_root().as_deref(),
        scope_dir,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn unit_capacity_auto_follows_the_cpu_count() {
        let cases = [
            (None, 1),
            (Some(1), 1),
            (Some(2), 2),
            (Some(4), 3),
            (Some(8), 3),
            (Some(24), 8),
        ];
        for (cpus, slots) in cases {
            assert_eq!(
                test_run_unit_capacity(cpus, TestRunConfig::default()),
                TestRunCapacity {
                    cpu: slots,
                    cpu_source: "auto",
                    memory_mib: slots * 512,
                    memory_source: "auto",
                },
                "{cpus:?}"
            );
        }
    }

    #[test]
    fn unit_capacity_configured_field_overrides_only_itself() {
        let slots_only = TestRunConfig {
            unit_capacity: Some(5),
            memory_mib: None,
        };
        assert_eq!(
            test_run_unit_capacity(Some(24), slots_only),
            TestRunCapacity {
                cpu: 5,
                cpu_source: "config",
                memory_mib: 5 * 512,
                memory_source: "auto",
            }
        );
        let memory_only = TestRunConfig {
            unit_capacity: None,
            memory_mib: Some(700),
        };
        assert_eq!(
            test_run_unit_capacity(Some(24), memory_only),
            TestRunCapacity {
                cpu: 8,
                cpu_source: "auto",
                memory_mib: 700,
                memory_source: "config",
            }
        );
    }

    #[test]
    fn config_absent_or_partial_yields_defaults_without_error() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("config.json");
        assert_eq!(
            load_test_run_config_from(&path).unwrap(),
            TestRunConfig::default()
        );
        let cases = [
            (r#"{"quickfix":{}}"#, None, None),
            (r#"{"testRun":{"unitCapacity":4}}"#, Some(4), None),
            (r#"{"testRun":{"memoryMib":900}}"#, None, Some(900)),
        ];
        for (text, unit_capacity, memory_mib) in cases {
            std::fs::write(&path, text).unwrap();
            assert_eq!(
                load_test_run_config_from(&path).unwrap(),
                TestRunConfig {
                    unit_capacity,
                    memory_mib,
                },
                "{text}"
            );
        }
    }

    #[test]
    fn config_malformed_content_names_the_path_field_and_value() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("config.json");
        let parser_error = serde_json::from_str::<serde_json::Value>("{")
            .unwrap_err()
            .to_string();
        let cases: [(&str, &[&str]); 9] = [
            ("{", &[&parser_error]),
            ("[1]", &["root", "array"]),
            (r#"{"testRun":7}"#, &["testRun", "7"]),
            (
                r#"{"testRun":{"unitCapacity":0}}"#,
                &["unitCapacity", "got 0"],
            ),
            (r#"{"testRun":{"memoryMib":-3}}"#, &["memoryMib", "got -3"]),
            (
                r#"{"testRun":{"unitCapacity":1.5}}"#,
                &["unitCapacity", "got 1.5"],
            ),
            (
                r#"{"testRun":{"unitCapacity":"two"}}"#,
                &["unitCapacity", r#"got "two""#],
            ),
            (r#"{"testRun":{"memoryMib":0}}"#, &["memoryMib", "got 0"]),
            (
                r#"{"testRun":{"unitCapacty":8}}"#,
                &["unitCapacty", "got 8"],
            ),
        ];
        for (text, expected) in cases {
            std::fs::write(&path, text).unwrap();
            let error = load_test_run_config_from(&path).unwrap_err();
            assert!(
                error.contains(&path.display().to_string()),
                "{text}: {error}"
            );
            for part in expected {
                assert!(error.contains(part), "{text}: {part} not in {error}");
            }
        }
    }

    #[test]
    fn machine_capacity_slots_take_the_smaller_of_cpu_and_memory() {
        let slots = |unit_capacity, memory_mib| {
            machine_capacity_slots(test_run_unit_capacity(
                Some(24),
                TestRunConfig {
                    unit_capacity,
                    memory_mib,
                },
            ))
        };
        assert_eq!(slots(None, None), 8);
        assert_eq!(slots(Some(12), None), 12);
        assert_eq!(slots(Some(12), Some(2048)), 4);
        assert_eq!(slots(Some(12), Some(100)), 1);
    }

    #[test]
    fn machine_capacity_resolve_orders_nested_machine_and_worktree() {
        let home = TempDir::new().unwrap();
        let state = home.path().join("state");
        let scope_a = home.path().join("a").join("scope");
        let scope_b = home.path().join("b").join("scope");
        let machine_a = machine_capacity_resolve(None, Some(&state), &scope_a);
        let machine_b = machine_capacity_resolve(None, Some(&state), &scope_b);
        assert_eq!(machine_a, machine_b);
        assert_eq!(machine_a.dir, state.join("test-run-capacity"));
        assert_eq!((machine_a.scope, machine_a.reason), ("machine", "default"));

        let missing = machine_capacity_resolve(None, None, &scope_a);
        assert_eq!(missing.dir, scope_a);
        assert_eq!(
            (missing.scope, missing.reason),
            ("worktree", "no-state-root")
        );

        // The state root is a file here, because that makes its directory impossible to create.
        let blocked = home.path().join("blocked");
        std::fs::write(&blocked, "not a directory").unwrap();
        let unwritable = machine_capacity_resolve(None, Some(&blocked), &scope_b);
        assert_eq!(unwritable.dir, scope_b);
        assert_eq!(
            (unwritable.scope, unwritable.reason),
            ("worktree", "state-root-unwritable")
        );

        let outer = home.path().join("outer");
        let nested_a = machine_capacity_resolve(Some(&outer), Some(&state), &scope_a);
        let nested_b = machine_capacity_resolve(Some(&outer), Some(&state), &scope_b);
        assert_eq!((nested_a.scope, nested_a.reason), ("nested", "outer-run"));
        assert!(nested_a.dir.starts_with(&outer), "{:?}", nested_a.dir);
        assert_ne!(nested_a.dir, nested_b.dir);
        assert_eq!(
            nested_a,
            machine_capacity_resolve(Some(&outer), None, &scope_a)
        );
    }

    fn slots_of(unit_capacity: u64) -> Result<TestRunConfig, String> {
        Ok(TestRunConfig {
            unit_capacity: Some(unit_capacity),
            memory_mib: Some(1 << 20),
        })
    }

    #[test]
    fn frozen_capacity_ignores_a_config_change_later_in_the_run() {
        let dir = TempDir::new().unwrap();
        let scope = CapacityScope::machine_capacity_worktree(dir.path(), "test");
        let first = scope.machine_capacity_frozen(|| slots_of(2)).unwrap();
        assert_eq!(first.cpu, 2);
        let later = scope.machine_capacity_frozen(|| slots_of(9)).unwrap();
        assert_eq!(later, first);
        // Another run gets its own scope and reads the config again.
        let other = CapacityScope::machine_capacity_worktree(dir.path(), "test");
        assert_eq!(
            other.machine_capacity_frozen(|| slots_of(9)).unwrap().cpu,
            9
        );
    }

    #[test]
    fn frozen_capacity_keeps_a_load_error_for_the_rest_of_the_run() {
        let dir = TempDir::new().unwrap();
        let scope = CapacityScope::machine_capacity_worktree(dir.path(), "test");
        let first = scope
            .machine_capacity_frozen(|| Err("config is not valid JSON".to_owned()))
            .unwrap_err();
        let later = scope.machine_capacity_frozen(|| slots_of(4)).unwrap_err();
        assert_eq!(later, first);
    }

    #[test]
    fn budget_jobs_use_the_frozen_capacity_of_the_scope() {
        let dir = TempDir::new().unwrap();
        let scope = CapacityScope::machine_capacity_worktree(dir.path(), "test");
        scope.machine_capacity_frozen(|| slots_of(5)).unwrap();
        let _budget = crate::regression::RegressionBudget::engine_budget_jobs(&scope).unwrap();
        let slots = std::fs::read_dir(dir.path())
            .unwrap()
            .filter(|entry| {
                entry
                    .as_ref()
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .starts_with("test-run-slot-")
            })
            .count();
        assert_eq!(slots, 5);
    }
}
