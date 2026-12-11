//! The criteria that a run froze for one task at preflight, and the checks that bind them.

use super::preflight_pin::{default_receipt_path, read_pin, read_preflight_pin};
use pipeline::preflight_pin::PinError;
use pipeline::support::receipt_path::resolve_receipt_path;
use std::path::Path;

#[derive(Clone)]
pub(in crate::commands) struct FrozenCriterionMapping {
    pub tp_id: String,
    pub criterion_id: String,
    pub task_id: String,
    pub gate_id: String,
    pub source_kind: Option<pipeline::report::CriterionSource>,
}

#[derive(Clone)]
pub(in crate::commands) struct FrozenCriterionMembership {
    pub bindings: Vec<pipeline::report::CriterionBinding>,
    pub mappings: Vec<FrozenCriterionMapping>,
}

impl FrozenCriterionMembership {
    pub(crate) fn parse(content: &serde_json::Value) -> Result<Self, String> {
        let bindings =
            serde_json::from_value(content["bindings"].clone()).map_err(|e| e.to_string())?;
        let mappings = content["mappings"]
            .as_array()
            .ok_or("criterion mappings missing")?
            .iter()
            .map(|row| {
                let text = |key: &str| {
                    row[key]
                        .as_str()
                        .filter(|value| !value.is_empty())
                        .map(str::to_owned)
                        .ok_or_else(|| format!("criterion {key} missing"))
                };
                let source_kind = row
                    .get("source_kind")
                    .map(|value| serde_json::from_value(value.clone()).map_err(|e| e.to_string()))
                    .transpose()?;
                Ok(FrozenCriterionMapping {
                    tp_id: text("tp_id")?,
                    criterion_id: text("criterion_id")?,
                    task_id: text("task_id")?,
                    gate_id: text("gate_id")?,
                    source_kind,
                })
            })
            .collect::<Result<Vec<_>, String>>()?;
        Ok(Self { bindings, mappings })
    }

    pub(crate) fn value(&self) -> serde_json::Value {
        serde_json::json!({"bindings":self.bindings,"mappings":self.mappings.iter().map(|row| {
            let mut value = serde_json::json!({"tp_id":row.tp_id,"criterion_id":row.criterion_id,"task_id":row.task_id,"gate_id":row.gate_id});
            if let Some(source) = &row.source_kind { value["source_kind"] = serde_json::json!(source); }
            value
        }).collect::<Vec<_>>()})
    }
}

pub(in crate::commands) fn load_criterion_membership(
    workdir: &Path,
    prompt: &Path,
    task: &str,
) -> Result<Option<FrozenCriterionMembership>, String> {
    let pin = match read_preflight_pin(workdir, prompt) {
        Ok(pin) => pin,
        Err(PinError::Missing) => return Ok(None),
        Err(_) => return Err("criterion membership run identity is malformed".into()),
    };
    let common =
        pipeline::support::git_dir::git_common_dir_in(workdir).map_err(|e| e.to_string())?;
    let store = pipeline::report::EvidenceStore::open(&common).map_err(|e| e.to_string())?;
    let pin_path = workdir.join(resolve_receipt_path(
        Some(prompt),
        None,
        "preflight.receipt.md",
    )?);
    let pin_text = std::fs::read_to_string(pin_path).map_err(|error| error.to_string())?;
    if pin_text
        .lines()
        .any(|line| line.starts_with("criterion_manifest_sha256: "))
    {
        let text = std::fs::read_to_string(prompt).map_err(|error| error.to_string())?;
        let manifest = read_criterion_manifest(workdir, prompt, &text)?
            .ok_or("missing frozen criterion manifest")?;
        let mut membership = FrozenCriterionMembership {
            bindings: Vec::new(),
            mappings: Vec::new(),
        };
        for (id, payload) in &manifest.contract.criteria {
            if !payload
                .mappings
                .iter()
                .any(|mapping| mapping.task_id == task)
            {
                continue;
            }
            let paths = payload
                .mappings
                .iter()
                .flat_map(|mapping| manifest.files[&mapping.task_id].iter().cloned())
                .collect::<std::collections::BTreeSet<_>>();
            membership
                .bindings
                .push(pipeline::report::CriterionBinding {
                    criterion_id: id.clone(),
                    spec_sha256: payload.spec_sha256().map_err(|error| error.to_string())?,
                    membership_sha256: manifest.membership_sha256.clone(),
                    artifact_set_sha256: pipeline::usage::digest_bytes(
                        &serde_json::to_vec(&paths).map_err(|error| error.to_string())?,
                    ),
                    artifact_snapshot_sha256: pipeline::report::artifact_snapshot(workdir, &paths)
                        .map_err(|error| error.to_string())?
                        .digest(),
                });
            membership
                .mappings
                .extend(
                    payload
                        .mappings
                        .iter()
                        .map(|mapping| FrozenCriterionMapping {
                            tp_id: mapping.tp_id.clone(),
                            criterion_id: id.clone(),
                            task_id: mapping.task_id.clone(),
                            gate_id: mapping.gate_id.clone(),
                            source_kind: Some(payload.declaration.source_kind.clone()),
                        }),
                );
        }
        return Ok(Some(membership));
    }
    if pin_text
        .lines()
        .any(|line| line == "criterion_membership: legacy-unknown")
    {
        let text = std::fs::read_to_string(prompt).map_err(|error| error.to_string())?;
        if pipeline::receipt::test_plan_table::has_criteria_column(&text) {
            return Err("Criteria added after legacy preflight: rerun normal preflight".into());
        }
        return Ok(None);
    }
    let record = match store.read(&pin.run_id, &format!("membership-{task}")) {
        Ok(record) => record,
        Err(pipeline::usage::StoreError::NotFound(_)) => return Ok(None),
        Err(error) => return Err(error.to_string()),
    };
    if record.source_kind != "criterion-membership" || record.task_id.as_deref() != Some(task) {
        return Err("criterion membership identity mismatch".into());
    }
    let mut membership = FrozenCriterionMembership::parse(&record.content)?;
    if membership.bindings.is_empty() {
        return Ok(Some(membership));
    }
    let prompt_text = std::fs::read_to_string(prompt).map_err(|e| e.to_string())?;
    for row in pipeline::receipt::test_plan_table::scan_test_plan_rows(&prompt_text) {
        let Some(declarations) = pipeline::receipt::test_plan_table::parse_criteria(&row)? else {
            continue;
        };
        pipeline::receipt::test_plan_table::strict_covered_task_ids(&row.covers_cell)
            .map_err(|error| format!("line {}: {error}", row.line))?;
        for declaration in declarations {
            for mapping in membership.mappings.iter_mut().filter(|mapping| {
                mapping.tp_id == row.id_cell && mapping.criterion_id == declaration.criterion_id
            }) {
                if mapping.gate_id != declaration.gate_id
                    || mapping
                        .source_kind
                        .as_ref()
                        .is_some_and(|source| *source != declaration.source_kind)
                {
                    return Err("criterion declaration differs from frozen mapping".into());
                }
                mapping.source_kind = Some(declaration.source_kind.clone());
            }
        }
    }
    let mut ids = std::collections::BTreeSet::new();
    for binding in &membership.bindings {
        if !ids.insert(&binding.criterion_id) {
            return Err("duplicate criterion binding".into());
        }
    }
    let mut combinations = std::collections::BTreeSet::new();
    for mapping in &membership.mappings {
        if !ids.contains(&mapping.criterion_id)
            || mapping.tp_id.is_empty()
            || mapping.task_id.is_empty()
            || mapping.gate_id.is_empty()
            || !combinations.insert((&mapping.task_id, &mapping.tp_id, &mapping.criterion_id))
        {
            return Err("invalid frozen criterion mapping".into());
        }
    }
    Ok(Some(membership))
}

pub(crate) fn criterion_outcome(outcome: Option<&str>) -> pipeline::report::CriterionStatus {
    use pipeline::report::CriterionStatus;
    match outcome {
        Some("pass" | "accepted") => CriterionStatus::Pass,
        Some("fail") => CriterionStatus::Fail,
        _ => CriterionStatus::Unverified,
    }
}

#[derive(Debug, Clone)]
pub(crate) struct CriterionManifest {
    pub contract: pipeline::receipt::test_plan_table::CriterionContract,
    pub membership_sha256: String,
    pub files: std::collections::BTreeMap<String, std::collections::BTreeSet<String>>,
    pub(crate) source_path: String,
    pub(crate) source_sha256: String,
}

pub(crate) fn read_criterion_manifest(
    repo: &Path,
    prompt: &Path,
    prompt_text: &str,
) -> Result<Option<CriterionManifest>, String> {
    let receipt = repo.join(default_receipt_path(prompt)?);
    let pin_text = match std::fs::read_to_string(&receipt) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            if pipeline::receipt::test_plan_table::has_criteria_column(prompt_text) {
                return Err(format!(
                    "{}: missing frozen criterion manifest",
                    receipt.display()
                ));
            }
            return Ok(None);
        }
        Err(error) => return Err(format!("{}: {error}", receipt.display())),
    };
    let Some(digest) = pin_text
        .lines()
        .find_map(|line| line.strip_prefix("criterion_manifest_sha256: "))
    else {
        if pipeline::receipt::test_plan_table::has_criteria_column(prompt_text) {
            return Err(format!(
                "{}: missing frozen criterion manifest",
                receipt.display()
            ));
        }
        return Ok(None);
    };
    if digest.len() != 64 || !digest.bytes().all(|ch| ch.is_ascii_hexdigit()) {
        return Err("invalid criterion manifest digest in preflight receipt".into());
    }
    let pin =
        read_pin(&repo.join(prompt)).map_err(|_| "criterion manifest run identity missing")?;
    let common =
        pipeline::support::git_dir::git_common_dir_in(repo).map_err(|error| error.to_string())?;
    let store =
        pipeline::report::EvidenceStore::open(&common).map_err(|error| error.to_string())?;
    let record = store
        .read(&pin.run_id, &format!("criterion-manifest-{digest}"))
        .map_err(|error| error.to_string())?;
    if record.source_kind != "criterion-manifest"
        || pipeline::usage::digest_bytes(
            &serde_json::to_vec(&record.content).map_err(|error| error.to_string())?,
        ) != digest
    {
        return Err("criterion manifest digest or identity mismatch".into());
    }
    let value = record.content;
    let field = |key: &str| {
        value[key]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| format!("criterion manifest missing {key}"))
    };
    let manifest = CriterionManifest {
        contract: pipeline::receipt::test_plan_table::CriterionContract {
            schema_version: 1,
            criteria: serde_json::from_value(value["contract"]["criteria"].clone())
                .map_err(|error| error.to_string())?,
        },
        membership_sha256: field("membership_sha256")?,
        files: serde_json::from_value(value["files"].clone()).map_err(|error| error.to_string())?,
        source_path: field("source_path")?,
        source_sha256: field("source_sha256")?,
    };
    if value["schema_version"] != 1
        || value["contract"]["schema_version"] != 1
        || manifest.contract.digest()? != manifest.membership_sha256
    {
        return Err("criterion membership digest mismatch".into());
    }
    let contract = pipeline::receipt::test_plan_table::parse_criterion_contract(prompt_text)?
        .ok_or("prompt is missing frozen Criteria declarations")?;
    if contract.digest()? != manifest.membership_sha256
        || contract.files(prompt_text)? != manifest.files
    {
        return Err(format!(
            "{}: frozen criterion spec, mapping, or **Files** drift (rerun gal pipeline-preflight to refresh the frozen manifest)",
            prompt.display()
        ));
    }
    Ok(Some(manifest))
}
