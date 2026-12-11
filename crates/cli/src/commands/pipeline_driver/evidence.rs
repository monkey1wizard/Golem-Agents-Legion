use super::*;

pub(super) fn repeated_repair_failure(prompt: &str, task: &str, root: &Path) -> Option<String> {
    let mut rounds: std::collections::BTreeMap<u64, (String, Vec<serde_json::Value>)> =
        std::collections::BTreeMap::new();
    let mut attempts = std::collections::BTreeSet::new();
    let mut fix_attempts = std::collections::BTreeSet::new();
    for line in prompt.lines() {
        let Some(raw) = line.strip_prefix("Pipeline Evidence:") else {
            continue;
        };
        let value: serde_json::Value = serde_json::from_str(raw.trim()).ok()?;
        let producer = value.get("producer")?.as_str()?;
        if !producer.eq_ignore_ascii_case("AUDITOR") {
            continue;
        }
        if structured_security_gate(line, "audit", task).is_err() {
            return None;
        }
        let round = value.get("repair_round")?.as_u64()?;
        if round == 0 {
            continue;
        }
        let fix_id = value.get("implement_fix_attempt_id")?.as_str()?.to_string();
        let attempt_id = value.get("attempt_id")?.as_str()?.to_string();
        if !completed_bound_attempt(root, &attempt_id, task, &["audit"])
            || !completed_bound_attempt(root, &fix_id, task, &["fix", "implement"])
            || !fix_attempts.insert(fix_id.clone())
        {
            return None;
        }
        if !attempts.insert(attempt_id) {
            return None;
        }
        let row = rounds
            .entry(round)
            .or_insert_with(|| (fix_id.clone(), Vec::new()));
        if row.0 != fix_id {
            return None;
        }
        row.1.push(value);
    }
    let mut latest_resolution: std::collections::BTreeMap<String, String> =
        std::collections::BTreeMap::new();
    let mut by_gate: std::collections::BTreeMap<
        (String, String, String),
        Vec<(u64, bool, Vec<String>)>,
    > = std::collections::BTreeMap::new();
    for (round, (_, records)) in &rounds {
        let mut gate_rows: std::collections::BTreeMap<
            (String, String, String),
            (bool, std::collections::BTreeSet<String>),
        > = std::collections::BTreeMap::new();
        for record in records {
            for gate in record.get("gates")?.as_array()? {
                let key = (
                    gate.get("gate_id")?.as_str()?.to_string(),
                    gate.get("premise_id")?.as_str()?.to_string(),
                    gate.get("premise_text")?.as_str()?.to_string(),
                );
                let failed = gate.get("outcome")?.as_str()? == "fail";
                let row = gate_rows
                    .entry(key)
                    .or_insert_with(|| (false, Default::default()));
                row.0 |= failed;
                for finding in gate.get("findings")?.as_array()? {
                    let id = finding.get("finding_id")?.as_str()?.to_string();
                    let resolution = finding.get("resolution")?.as_str()?.to_string();
                    latest_resolution.insert(id.clone(), resolution.clone());
                    if failed
                        && matches!(
                            finding.get("origin")?.as_str()?,
                            "fix-regression" | "missing-contract"
                        )
                        && resolution == "open"
                    {
                        row.1.insert(id);
                    }
                }
            }
        }
        for (key, (failed, finding_ids)) in gate_rows {
            by_gate.entry(key).or_default().push((
                *round,
                failed,
                finding_ids.into_iter().collect(),
            ));
        }
    }
    for ((gate, premise, _premise_text), observations) in by_gate {
        let mut previous_failure = None;
        for (round, failed, finding_ids) in observations {
            let failure = failed
                && finding_ids.iter().any(|id| {
                    latest_resolution
                        .get(id)
                        .is_some_and(|state| state == "open")
                });
            if failure && previous_failure == Some(round.saturating_sub(1)) {
                let reason = format!(
                    "design-defect:gate={gate};premise={premise};rounds={}-{}",
                    round - 1,
                    round
                );
                return Some(reason);
            }
            previous_failure = if failure { Some(round) } else { None };
        }
    }
    None
}
