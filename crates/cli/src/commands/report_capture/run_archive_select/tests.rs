use super::*;
use crate::commands::report_capture::tests::ZipFixture;

const EXE: &[u8] = b"MZ\x90\0marker-bytes-of-the-copy";

fn write_scope_file(fixture: &ZipFixture, name: &str, bytes: &[u8]) -> PathBuf {
    let path = fixture.root.join(".dev/pipeline/zip").join(name);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, bytes).unwrap();
    path
}

/// A run with a log and an executable copy below `test-runs`, ended and ready to archive.
fn ended_run_with_executable() -> (ZipFixture, PathBuf) {
    let fixture = ZipFixture::committed_zip_fixture();
    fixture.start_zip_run(&fixture.root, "run-zip", json!({}));
    write_scope_file(&fixture, "task-a/executor.log", b"executor log");
    let binary = write_scope_file(&fixture, "task-a/test-runs/gal.exe", EXE);
    fixture.end_zip_run(&fixture.root, "run-zip");
    (fixture, binary)
}

fn zip_text(archive: &RunArchive) -> BTreeMap<String, String> {
    use std::io::Read;
    let mut reader = zip::ZipArchive::new(fs::File::open(&archive.path).unwrap()).unwrap();
    (0..reader.len())
        .map(|index| {
            let mut file = reader.by_index(index).unwrap();
            let name = file.name().unwrap().into_owned();
            let mut text = String::new();
            file.read_to_string(&mut text).unwrap();
            (name, text)
        })
        .collect()
}

/// The refusal of the boundary archive for the run, which must exist.
fn boundary_error(fixture: &ZipFixture) -> String {
    match boundary_sources(fixture) {
        Ok(_) => panic!("the boundary archive accepted the scope"),
        Err(error) => error.to_string(),
    }
}

/// The scope files that the boundary archive collects for the run and the sources it reads from
/// them. This is the step of `archive_sources` that refuses a non-text file. The run here has no
/// success handoff, so the rest of that command cannot start.
fn boundary_sources(
    fixture: &ZipFixture,
) -> Result<(BTreeSet<PathBuf>, Vec<ArchivedSource>), CaptureError> {
    let files = archive_primary_files(
        &fixture.common,
        &fixture.root,
        "run-zip",
        "zip",
        &BTreeSet::new(),
    )?;
    // A path that no longer exists is a source without bytes, as in `read_archive_sources`.
    let mut sources = Vec::new();
    for path in files.iter().filter(|path| path.exists()) {
        sources.push(archived_source(SourceClass::Live, path, &fs::read(path)?)?);
    }
    Ok((files, sources))
}

#[test]
fn an_unregistered_executable_copy_is_left_out_and_the_whole_chain_succeeds() {
    let (fixture, binary) = ended_run_with_executable();
    let archive = fixture.assemble_zip(&fixture.root, "run-zip").unwrap();
    let entries = zip_text(&archive);
    assert!(entries
        .values()
        .all(|body| !body.contains("marker-bytes-of-the-copy")));
    let manifest: Value = serde_json::from_str(&entries["manifest.json"]).unwrap();
    assert!(manifest["gaps"]
        .to_string()
        .contains("test-run executable copy left out: .dev/pipeline/zip/task-a/test-runs/gal.exe"));
    let left_out = &manifest["left_out_executables"][0];
    assert_eq!(left_out["sha256"], digest_bytes(EXE));
    assert_eq!(left_out["length"], EXE.len());
    assert!(left_out.get("path").is_none(), "{left_out}");

    // The boundary source set leaves the copy out, and the cleanup of the run leaves it on disk.
    let (files, sources) = boundary_sources(&fixture).unwrap();
    assert!(!files.contains(&binary));
    assert!(sources.iter().all(|source| source.path != binary));
    let identity = ArchiveIdentity::Run("run-zip".into());
    clean_archived_run(&fixture.root, &identity).unwrap();
    assert_eq!(fs::read(&binary).unwrap(), EXE);
}

#[test]
fn the_boundary_archive_refuses_an_executable_changed_after_the_terminal_archive() {
    let (fixture, binary) = ended_run_with_executable();
    fixture.assemble_zip(&fixture.root, "run-zip").unwrap();
    fs::write(&binary, b"MZ\x90\0another copy").unwrap();
    let error = boundary_error(&fixture);
    assert!(error.contains("non-text archive source"), "{error}");
}

#[test]
fn the_boundary_archive_refuses_a_second_executable_that_is_not_on_the_list() {
    let (fixture, _binary) = ended_run_with_executable();
    fixture.assemble_zip(&fixture.root, "run-zip").unwrap();
    write_scope_file(&fixture, "task-b/test-runs/second.exe", EXE);
    let error = boundary_error(&fixture);
    assert!(error.contains("non-text archive source"), "{error}");
}

#[test]
fn a_binary_with_no_left_out_list_is_refused_by_both_archives() {
    let fixture = ZipFixture::committed_zip_fixture();
    fixture.start_zip_run(&fixture.root, "run-zip", json!({}));
    write_scope_file(&fixture, "task-a/tp05-run/gal.exe", EXE);
    fixture.end_zip_run(&fixture.root, "run-zip");
    let error = fixture
        .assemble_zip(&fixture.root, "run-zip")
        .unwrap_err()
        .to_string();
    assert!(error.contains("non-text archive source"), "{error}");
    assert!(error.contains("tp05-run"), "{error}");
    let boundary = boundary_error(&fixture);
    assert!(boundary.contains("non-text archive source"), "{boundary}");
}

#[test]
fn an_executable_named_by_a_record_is_refused_not_left_out() {
    let fixture = ZipFixture::committed_zip_fixture();
    fixture.start_zip_run(&fixture.root, "run-zip", json!({}));
    let binary = write_scope_file(&fixture, "task-a/test-runs/gal.exe", EXE);
    fixture.record_zip_attempt(
        "run-zip",
        "names-the-binary",
        "test-1",
        json!({"stdout_path": binary}),
    );
    fixture.end_zip_run(&fixture.root, "run-zip");
    let error = fixture
        .assemble_zip(&fixture.root, "run-zip")
        .unwrap_err()
        .to_string();
    assert!(error.contains("non-text archive source"), "{error}");
}

#[test]
fn an_executable_named_by_a_parsed_file_comes_back_and_is_refused() {
    let fixture = ZipFixture::committed_zip_fixture();
    fixture.start_zip_run(&fixture.root, "run-zip", json!({}));
    let binary = write_scope_file(&fixture, "task-a/test-runs/gal.exe", EXE);
    write_scope_file(
        &fixture,
        "task-a/output.json",
        json!({"run_id": "run-zip", "stdout_path": binary})
            .to_string()
            .as_bytes(),
    );
    fixture.end_zip_run(&fixture.root, "run-zip");
    let error = fixture
        .assemble_zip(&fixture.root, "run-zip")
        .unwrap_err()
        .to_string();
    assert!(error.contains("non-text archive source"), "{error}");
}

#[test]
fn a_text_file_below_test_runs_is_archived_as_before() {
    let fixture = ZipFixture::committed_zip_fixture();
    fixture.start_zip_run(&fixture.root, "run-zip", json!({}));
    write_scope_file(&fixture, "task-a/test-runs/notes.txt", b"plain notes");
    fixture.end_zip_run(&fixture.root, "run-zip");
    let archive = fixture.assemble_zip(&fixture.root, "run-zip").unwrap();
    let entries = zip_text(&archive);
    assert!(entries.values().any(|body| body.contains("plain notes")));
    let manifest: Value = serde_json::from_str(&entries["manifest.json"]).unwrap();
    assert!(manifest.get("left_out_executables").is_none());
}
