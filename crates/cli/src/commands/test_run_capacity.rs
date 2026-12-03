//! Per-run unit capacity of `gal test-run`, from the logical CPU count and the optional
//! `testRun` object of the machine config file.

use std::path::Path;

/// Memory that the automatic memory budget grants to each CPU slot, in MiB.
const MEMORY_MIB_PER_SLOT: u64 = 512;

/// The `testRun` object of the machine config. An absent field takes the automatic value.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct TestRunConfig {
    pub(crate) unit_capacity: Option<u64>,
    pub(crate) memory_mib: Option<u64>,
}

/// The capacity of one run and where each of its two values came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TestRunCapacity {
    pub(crate) cpu: u64,
    pub(crate) cpu_source: &'static str,
    pub(crate) memory_mib: u64,
    pub(crate) memory_source: &'static str,
}

/// CPU slots and memory budget of one run. A configured value wins. Without one, the CPU slots
/// are a third of the logical CPUs but never fewer than `min(cpus, 3)`, an unknown CPU count gives
/// one slot, and the memory budget is large enough that memory does not limit the slots.
pub(crate) fn test_run_unit_capacity(
    cpus: Option<usize>,
    config: TestRunConfig,
) -> TestRunCapacity {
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
pub(crate) fn parse_test_run_config(root: &serde_json::Value) -> Result<TestRunConfig, String> {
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
pub(crate) fn load_test_run_config_from(path: &Path) -> Result<TestRunConfig, String> {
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
pub(crate) fn load_test_run_config() -> Result<TestRunConfig, String> {
    match gal_foundation::paths::machine_config_path() {
        Some(path) => load_test_run_config_from(&path),
        None => Ok(TestRunConfig::default()),
    }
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
}
