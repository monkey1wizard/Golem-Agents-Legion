use super::super::documentation_verification::{
    self,
    trusted_proof_fixture::{plan, task_id, write_policy, write_repo, TRUSTED_ARGV},
};
use super::*;

const FOUR_FILES: [&str; 4] = [
    "docs/structure/structure-map.ndjson",
    "docs/workflows.md",
    "docs/configuration.md",
    "docs/setup.md",
];

#[test]
fn trusted_proof_command_four_file_fixture_passes_criterion_freeze() {
    let acceptance = format!("`{TRUSTED_ARGV}`");
    let text = plan(&[(2, &FOUR_FILES, &acceptance)]);
    let temp = tempfile::tempdir().unwrap();
    let prompt = write_repo(temp.path(), &text, &FOUR_FILES);
    write_policy(temp.path(), &[TRUSTED_ARGV]);
    assert!(freeze_criterion_manifest(temp.path(), &prompt, &text, "")
        .unwrap()
        .is_none());
    // The Acceptance proof command does not reach the parsed set.
    let parsed: std::collections::BTreeSet<String> =
        pipeline::task_spec::parse_plan_task_files(&text, &task_id(2))
            .unwrap()
            .into_iter()
            .collect();
    assert_eq!(
        parsed,
        FOUR_FILES.iter().map(|file| file.to_string()).collect()
    );
    assert!(!pipeline::doc_config::documentation_path_matches(
        "docs/",
        "docs/structure/structure-map.ndjson"
    ));
}

#[test]
fn criterion_freeze_accepts_dot_slash_root_files() {
    let files = ["./go.mod", "./go.sum", "./main.go"];
    let acceptance = format!("`{TRUSTED_ARGV}`");
    let text = plan(&[(2, &files, &acceptance)]);
    let temp = tempfile::tempdir().unwrap();
    let prompt = write_repo(temp.path(), &text, &files);
    write_policy(temp.path(), &[TRUSTED_ARGV]);
    assert!(freeze_criterion_manifest(temp.path(), &prompt, &text, "")
        .unwrap()
        .is_none());
    let contract = pipeline::receipt::test_plan_table::parse_criterion_contract(&text)
        .unwrap()
        .unwrap();
    let frozen = contract.files(&text).unwrap();
    assert_eq!(
        frozen[&task_id(2)],
        ["go.mod", "go.sum", "main.go"]
            .into_iter()
            .map(str::to_owned)
            .collect()
    );
    // The driver reads the same set, so the artifact set digests agree.
    assert_eq!(
        super::super::dispatch::phase_evidence::criterion_artifact_paths(
            &text,
            [task_id(2).as_str()].into_iter()
        )
        .unwrap(),
        frozen[&task_id(2)]
    );
}

#[test]
fn trusted_proof_command_mixed_fixture_sets_agree_across_consumers() {
    let files = ["crates/a/b.rs", "docs/my guide.md"];
    let acceptance = format!("`{TRUSTED_ARGV}`");
    let text = plan(&[(3, &files, &acceptance)]);
    let temp = tempfile::tempdir().unwrap();
    let prompt = write_repo(temp.path(), &text, &files);
    write_policy(temp.path(), &[TRUSTED_ARGV]);
    let task = task_id(3);
    let expected: std::collections::BTreeSet<String> =
        files.iter().map(|file| file.to_string()).collect();
    let stripped = documentation_verification::without_trusted_proof_spans(temp.path(), &text);

    assert!(freeze_criterion_manifest(temp.path(), &prompt, &text, "")
        .unwrap()
        .is_none());
    // Plan consumers read the raw text. The proof command changes nothing.
    let parsed: std::collections::BTreeSet<String> =
        pipeline::task_spec::parse_plan_task_files(&text, &task)
            .unwrap()
            .into_iter()
            .collect();
    // A raw spec keeps the generic extraction over the stripped text.
    let raw_spec: std::collections::BTreeSet<String> =
        pipeline::task_spec::extract_affected_file_paths(&stripped, &task)
            .into_iter()
            .collect();
    assert_eq!(parsed, expected);
    assert_eq!(raw_spec, expected);
    assert!(!parsed.iter().any(|path| path.contains("check.mjs")));
}
