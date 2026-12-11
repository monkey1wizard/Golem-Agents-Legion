use super::*;

const RUN: &str = "run-left-out";

/// A scope with the executable copy under test-runs and a store that holds a saved selection.
struct LeftOutFixture {
    _temp: tempfile::TempDir,
    common: PathBuf,
    binary: PathBuf,
    files: BTreeSet<PathBuf>,
}

fn left_out_fixture(selection: impl Fn(&Path, &str, usize) -> Option<Value>) -> LeftOutFixture {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let common = root.join("common");
    fs::create_dir_all(&common).unwrap();
    let binary = root.join(".dev/pipeline/scope-a/task-one/test-runs/gal.exe");
    fs::create_dir_all(binary.parent().unwrap()).unwrap();
    let bytes = b"MZ\x90\0exe bytes";
    fs::write(&binary, bytes).unwrap();
    let text = root.join(".dev/pipeline/scope-a/note.txt");
    fs::write(&text, "text").unwrap();
    if let Some(manifest) = selection(&binary, &digest_bytes(bytes), bytes.len()) {
        EvidenceStore::open(&common)
            .unwrap()
            .publish(&event(
                RUN,
                "op-0000000000000001",
                SELECTION_EVENT,
                "pipeline",
                SELECTION_EVENT,
                manifest,
            ))
            .unwrap();
    }
    LeftOutFixture {
        _temp: temp,
        common,
        files: BTreeSet::from([binary.clone(), text]),
        binary,
    }
}

fn listed(path: &Path, sha256: &str, length: usize) -> Option<Value> {
    Some(json!({
        "identity": {"kind": "run", "id": RUN},
        "left_out_executables": [{"path": path, "label": "x", "sha256": sha256, "length": length}],
    }))
}

fn after_boundary_drop(fixture: &mut LeftOutFixture) -> BTreeSet<PathBuf> {
    drop_left_out_executables(&fixture.common, RUN, &mut fixture.files).unwrap();
    fixture.files.clone()
}

#[test]
fn boundary_leaves_out_a_listed_executable_whose_bytes_are_unchanged() {
    let mut fixture = left_out_fixture(listed);
    let files = after_boundary_drop(&mut fixture);
    assert!(!files.contains(&fixture.binary));
    assert_eq!(files.len(), 1);
}

#[test]
fn boundary_keeps_an_executable_changed_after_the_terminal_archive() {
    let mut fixture = left_out_fixture(listed);
    fs::write(&fixture.binary, b"MZ\x90\0other bytes!").unwrap();
    assert!(after_boundary_drop(&mut fixture).contains(&fixture.binary));
}

#[test]
fn boundary_keeps_a_second_executable_that_is_not_on_the_list() {
    let mut fixture = left_out_fixture(listed);
    let second = fixture.binary.with_file_name("second.exe");
    fs::write(&second, b"MZ\x90\0exe bytes").unwrap();
    fixture.files.insert(second.clone());
    let files = after_boundary_drop(&mut fixture);
    assert!(files.contains(&second));
    assert!(!files.contains(&fixture.binary));
}

#[test]
fn boundary_keeps_every_file_without_a_list_a_selection_or_the_same_run() {
    let mut without_list = left_out_fixture(|_, _, _| Some(json!({"identity": {"id": RUN}})));
    assert!(after_boundary_drop(&mut without_list).contains(&without_list.binary));
    let mut without_selection = left_out_fixture(|_, _, _| None);
    assert!(after_boundary_drop(&mut without_selection).contains(&without_selection.binary));
    let mut other_run = left_out_fixture(|path, sha256, length| {
        let mut manifest = listed(path, sha256, length)?;
        manifest["identity"]["id"] = json!("another-run");
        Some(manifest)
    });
    assert!(after_boundary_drop(&mut other_run).contains(&other_run.binary));
}
