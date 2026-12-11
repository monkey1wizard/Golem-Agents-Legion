//! The one rule that says whether a run record still describes the contract of a task.

use serde_json::Value;

/// True when `record` carries the same contract as the digests given now. The task digest decides
/// when both sides have it, and the prompt digest otherwise. A side without any digest pair never
/// matches.
pub fn contract_digests_match(
    record: &Value,
    task_digest: Option<&str>,
    prompt_digest: Option<&str>,
) -> bool {
    let task_level = record["task_contract_digest"].as_str().zip(task_digest);
    let prompt_level = record["contract_digest"].as_str().zip(prompt_digest);
    task_level
        .or(prompt_level)
        .is_some_and(|(before, now)| before == now)
}

/// True when the contract that `record` tested is the contract of `task` in `prompt` now. A record
/// that has a task digest is judged by the task digest, and any other record by the prompt digest.
pub fn contract_unchanged(record: &Value, prompt: &str, task: &str) -> bool {
    let task_digest = pipeline::task_spec::task_contract_digest(prompt, task);
    let prompt_digest = pipeline::task_spec::immutable_task_digest(prompt);
    contract_digests_match(record, Some(&task_digest), Some(&prompt_digest))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_task_digest_decides_when_both_sides_have_it() {
        let record = json!({"contract_digest": "v1:a", "task_contract_digest": "v2-task:a"});
        assert!(contract_digests_match(
            &record,
            Some("v2-task:a"),
            Some("v1:other")
        ));
        assert!(!contract_digests_match(
            &record,
            Some("v2-task:b"),
            Some("v1:a")
        ));
    }

    #[test]
    fn the_prompt_digest_decides_without_a_task_digest() {
        let record = json!({"contract_digest": "v1:a"});
        assert!(contract_digests_match(
            &record,
            Some("v2-task:x"),
            Some("v1:a")
        ));
        assert!(!contract_digests_match(&record, None, Some("v1:b")));
        assert!(!contract_digests_match(&record, None, None));
        assert!(!contract_digests_match(
            &json!({}),
            Some("v2-task:a"),
            Some("v1:a")
        ));
    }

    #[test]
    fn a_sentence_added_to_the_results_sections_keeps_the_contract() {
        let task = format!("T-{:02}", 1);
        let prompt =
            format!("## Tasks\n- [ ] {task} — guide\n  - **Files**: `a.md`\n\n## Test Results\n");
        let prompt = prompt.as_str();
        let record = json!({
            "contract_digest": pipeline::task_spec::immutable_task_digest(prompt),
            "task_contract_digest": pipeline::task_spec::task_contract_digest(prompt, &task),
        });
        assert!(contract_unchanged(&record, prompt, &task));
        let added = prompt.replace("## Test Results\n", "## Test Results\n\nA run sentence.\n");
        assert!(contract_unchanged(&record, &added, &task));
        let edited = prompt.replace("a.md", "b.md");
        assert!(!contract_unchanged(&record, &edited, &task));
    }
}
