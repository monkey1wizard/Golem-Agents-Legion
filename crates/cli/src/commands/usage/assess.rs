use super::*;

pub(super) const ASSESS_USAGE: &str =
    "usage: gal usage assess --run <run-id> --snapshot <snapshot-id> --input <path>";

/// Parses `usage assess` and its options. `args[0]` is the command name.
pub(crate) fn parse_assess_request(args: &[String]) -> Result<AssessRequest, String> {
    if args.get(1).map(String::as_str) != Some("assess") {
        return Err(ASSESS_USAGE.to_owned());
    }
    let mut run_id: Option<String> = None;
    let mut snapshot_id: Option<String> = None;
    let mut input_path: Option<String> = None;
    let mut rest = args[2..].iter();
    while let Some(flag) = rest.next() {
        let slot = match flag.as_str() {
            "--run" => &mut run_id,
            "--snapshot" => &mut snapshot_id,
            "--input" => &mut input_path,
            other => return Err(format!("unknown option `{other}`. {ASSESS_USAGE}")),
        };
        let value = rest
            .next()
            .ok_or_else(|| format!("`{flag}` needs a value. {ASSESS_USAGE}"))?;
        if slot.replace(value.clone()).is_some() {
            return Err(format!("`{flag}` is given more than once"));
        }
    }
    Ok(AssessRequest {
        run_id: run_id.ok_or_else(|| format!("`--run` is required. {ASSESS_USAGE}"))?,
        snapshot_id: snapshot_id
            .ok_or_else(|| format!("`--snapshot` is required. {ASSESS_USAGE}"))?,
        input_path: PathBuf::from(
            input_path.ok_or_else(|| format!("`--input` is required. {ASSESS_USAGE}"))?,
        ),
    })
}

/// Handler for `gal usage assess`. Appends one judgment on an existing snapshot.
pub(super) fn cmd_assess(args: &[String]) -> ExitCode {
    let request = match parse_assess_request(args) {
        Ok(request) => request,
        Err(message) => {
            eprintln!("gal usage: {message}");
            return ExitCode::Usage;
        }
    };
    let input = match fs::read(&request.input_path) {
        Ok(bytes) => bytes,
        Err(error) => {
            eprintln!(
                "gal usage: cannot read input `{}`: {error}",
                request.input_path.display()
            );
            return ExitCode::Usage;
        }
    };
    let common_dir = match git_common_dir() {
        Ok(path) => path,
        Err(message) => {
            eprintln!("gal usage: {message}");
            return ExitCode::Error;
        }
    };
    let store = match UsageStore::open(&common_dir) {
        Ok(store) => store,
        Err(error) => {
            eprintln!("gal usage: {error}");
            return ExitCode::Error;
        }
    };
    let rebuild = store_rebuild(&store, &request.run_id);
    execute_assess(
        &store,
        &request,
        &input,
        &rebuild,
        usage_capture::unix_ms_now(),
        &mut std::io::stdout(),
        &mut std::io::stderr(),
    )
}

/// Checks and publishes one judgment. Text goes to `out`, and every diagnostic goes to `err`.
pub(super) fn execute_assess(
    store: &UsageStore,
    request: &AssessRequest,
    input: &[u8],
    rebuild: &dyn Fn(&UsageSnapshot) -> Option<Reconciliation>,
    recorded_at_unix_ms: u64,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> ExitCode {
    let written = match write_assessment(store, request, input, rebuild, recorded_at_unix_ms) {
        Ok(written) => written,
        Err(ReportError::Usage(message)) => {
            let _ = writeln!(err, "gal usage: {message}");
            return ExitCode::Usage;
        }
        Err(ReportError::Integrity(message)) => {
            let _ = writeln!(err, "gal usage: {message}");
            return ExitCode::Error;
        }
    };
    if out
        .write_all(render_assessment_written(&written).as_bytes())
        .is_err()
    {
        return ExitCode::Error;
    }
    ExitCode::Success
}
