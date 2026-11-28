use sha2::{Digest, Sha256};
use std::process::Command;
use tempfile::TempDir;

mod common;
use common::test_gal_exe;

#[test]
#[ignore = "requires the private source-plan inventory"]
fn every_source_plan_passes_diagram_format() {
    let repository_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let plans_dir = repository_root.join(".dev/plans");
    assert!(
        plans_dir.is_dir(),
        "source plan directory is missing: {}",
        plans_dir.display()
    );

    let mut plans = std::fs::read_dir(&plans_dir)
        .unwrap_or_else(|error| panic!("cannot read {}: {error}", plans_dir.display()))
        .map(|entry| {
            entry
                .unwrap_or_else(|error| panic!("cannot read source plan entry: {error}"))
                .path()
        })
        .filter(|path| {
            path.extension().is_some_and(|extension| extension == "md")
                && !path.to_string_lossy().ends_with(".prompt.md")
                && !path.to_string_lossy().ends_with(".receipt.md")
        })
        .collect::<Vec<_>>();
    plans.sort();
    assert!(!plans.is_empty(), "source plan inventory is empty");

    let receipts_dir = TempDir::new().expect("cannot create temporary receipt directory");
    println!("source plan inventory count: {}", plans.len());
    let mut failures = Vec::new();

    for (index, plan_path) in plans.iter().enumerate() {
        let source = std::fs::read(plan_path)
            .unwrap_or_else(|error| panic!("cannot read {}: {error}", plan_path.display()));
        let source_hash = format!("{:x}", Sha256::digest(&source));
        let receipt_path = receipts_dir.path().join(format!("receipt-{index}.md"));
        let output = Command::new(test_gal_exe())
            .current_dir(&repository_root)
            .args([
                "planning-check",
                plan_path.to_str().expect("plan path is not valid UTF-8"),
                "--receipt",
                receipt_path
                    .to_str()
                    .expect("receipt path is not valid UTF-8"),
            ])
            .output()
            .unwrap_or_else(|error| {
                panic!(
                    "cannot run planning-check for {}: {error}",
                    plan_path.display()
                )
            });
        let receipt = std::fs::read_to_string(&receipt_path).unwrap_or_else(|error| {
            panic!(
                "planning-check wrote no readable receipt for {}: {error}\nstdout:\n{}\nstderr:\n{}",
                plan_path.display(),
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            )
        });
        let diagram_rows = receipt
            .lines()
            .filter(|line| line.starts_with("| diagram-format |"))
            .collect::<Vec<_>>();

        println!(
            "\nsource: {}\nsha256: {}\nreceipt:\n{}",
            plan_path.display(),
            source_hash,
            receipt
        );
        if diagram_rows.len() != 1 || !diagram_rows[0].starts_with("| diagram-format | pass |") {
            failures.push(format!(
                "{}: expected exactly one passing diagram-format row, found {:?}",
                plan_path.display(),
                diagram_rows
            ));
        }
    }

    assert!(
        failures.is_empty(),
        "diagram-format inventory failures:\n{}",
        failures.join("\n")
    );
}
