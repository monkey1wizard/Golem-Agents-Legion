use super::*;
use pipeline::support::git_dir::git_common_dir_in;

/// Handler for `gal usage ...`. Reads the store under the repository's Git common directory.
pub(crate) fn cmd_usage(args: &[String]) -> ExitCode {
    if args.get(1).map(String::as_str) == Some("criterion-result") {
        return cmd_criterion_result(args);
    }
    if args.get(1).map(String::as_str) == Some("correction") {
        return cmd_correction(args);
    }
    if matches!(args.get(1).map(String::as_str), Some("begin" | "end")) {
        return cmd_operation(args);
    }
    if args.get(1).map(String::as_str) == Some("collect") {
        return cmd_collect(args);
    }
    if args.get(1).map(String::as_str) == Some("assess") {
        return cmd_assess(args);
    }
    let request = match parse_request(args) {
        Ok(request) => request,
        Err(message) => {
            eprintln!("gal usage: {message}");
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
    execute(
        &store,
        &request,
        &rebuild,
        &mut std::io::stdout(),
        &mut std::io::stderr(),
    )
}

pub(super) fn valid_capture_input_args(args: &[String]) -> bool {
    args.len() == 4 && args[2] == "--input" && !args[3].is_empty() && !args[3].starts_with("--")
}

pub(crate) fn usage_requires_handoff(args: &[String]) -> bool {
    match args.get(1).map(String::as_str) {
        Some("begin" | "end") => parse_operation_args(args).is_some(),
        Some("criterion-result" | "correction") => valid_capture_input_args(args),
        Some("collect") => parse_collect_request(args).is_ok(),
        Some("assess") => parse_assess_request(args).is_ok(),
        _ => false,
    }
}

pub(super) fn cmd_criterion_result(args: &[String]) -> ExitCode {
    if !valid_capture_input_args(args) {
        eprintln!("usage: gal usage criterion-result --input <json-path>");
        return ExitCode::Usage;
    }
    let bytes = match fs::read(&args[3]) {
        Ok(bytes) => bytes,
        Err(error) => {
            eprintln!("gal usage criterion-result: {error}");
            return ExitCode::Error;
        }
    };
    let result =
        crate::commands::report_capture::criterion_result_input(&bytes).and_then(|input| {
            let worktree = pipeline::support::worktree_root::current_worktree_root()
                .map_err(crate::commands::run_state::evidence_record::CaptureError::from)?;
            let common = git_common_dir_in(&worktree)
                .map_err(crate::commands::run_state::evidence_record::CaptureError)?;
            crate::commands::report_capture::register_criterion_result(&common, &worktree, input)
        });
    match result {
        Ok(output) => {
            println!("{output}");
            ExitCode::Success
        }
        Err(error) => {
            eprintln!("gal usage criterion-result: {error}");
            ExitCode::Usage
        }
    }
}

pub(super) fn cmd_correction(args: &[String]) -> ExitCode {
    if !valid_capture_input_args(args) {
        eprintln!("usage: gal usage correction --input <json-path>");
        return ExitCode::Usage;
    }
    let input = match fs::read(&args[3]) {
        Ok(bytes) => match crate::commands::report_capture::correction_input(&bytes) {
            Ok(input) => input,
            Err(error) => {
                eprintln!("gal usage correction: {error}");
                return ExitCode::Usage;
            }
        },
        Err(error) => {
            eprintln!("gal usage correction: {error}");
            return ExitCode::Error;
        }
    };
    let worktree = match pipeline::support::worktree_root::current_worktree_root() {
        Ok(path) => path,
        Err(error) => {
            eprintln!("gal usage correction: {error}");
            return ExitCode::Error;
        }
    };
    let result = git_common_dir_in(&worktree)
        .map_err(crate::commands::run_state::evidence_record::CaptureError)
        .and_then(|common| {
            crate::commands::report_capture::register_correction(&common, &worktree, input)
        });
    match result {
        Ok(output) => {
            println!("{output}");
            ExitCode::Success
        }
        Err(error) => {
            eprintln!("gal usage correction: {error}");
            ExitCode::Error
        }
    }
}

pub(super) fn parse_operation_args(args: &[String]) -> Option<BTreeMap<&str, &str>> {
    if !matches!(args.get(1).map(String::as_str), Some("begin" | "end")) {
        return None;
    }
    let mut flags = BTreeMap::new();
    let mut iter = args[2..].iter();
    while let Some(flag) = iter.next() {
        let Some(value) = iter.next() else {
            return None;
        };
        if !flag.starts_with("--")
            || value.starts_with("--")
            || value.is_empty()
            || flags.insert(flag.as_str(), value.as_str()).is_some()
        {
            return None;
        }
    }
    let get = |key| flags.get(key).copied();
    let is_begin = args[1] == "begin";
    let valid = if is_begin {
        flags.keys().all(|x| {
            [
                "--phase",
                "--invocation",
                "--run",
                "--worktree",
                "--host",
                "--host-session",
            ]
            .contains(x)
        }) && get("--worktree").is_some_and(|p| Path::new(p).is_absolute())
            && get("--host").is_some()
            && match get("--phase") {
                Some("planning") => get("--invocation").is_some() && get("--run").is_none(),
                Some("finalize") => get("--run").is_some() && get("--invocation").is_none(),
                _ => false,
            }
    } else {
        flags
            .keys()
            .all(|x| ["--operation", "--status", "--plan", "--reason"].contains(x))
            && get("--operation").is_some_and(|op| {
                op.strip_prefix("op-").is_some_and(|hex| {
                    hex.len() == 16
                        && hex
                            .bytes()
                            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
                })
            })
            && match get("--status") {
                Some("completed") => get("--reason").is_none(),
                Some("stopped") => get("--reason").is_some_and(is_stop_reason),
                _ => false,
            }
    };
    valid.then_some(flags)
}

/// The operation input of a validated `usage begin`. The command names no plan, so the operation
/// is associated with none. The owner is the host process above this command, because this
/// command ends long before the operation does.
pub(super) fn operation_begin_input(
    flags: &BTreeMap<&str, &str>,
    invocation: String,
) -> crate::commands::report_capture::BeginInput {
    let get = |key| flags.get(key).copied();
    crate::commands::report_capture::BeginInput {
        phase: get("--phase").unwrap_or_default().into(),
        invocation_id: invocation,
        run_id: get("--run").map(str::to_owned),
        worktree: PathBuf::from(get("--worktree").unwrap_or_default()),
        host: get("--host").unwrap_or_default().into(),
        host_session: get("--host-session").map(str::to_owned),
        owner_pid: dispatch::dispatch::host_ancestor_pid(get("--host").unwrap_or_default()),
        plan_scope: None,
    }
}

pub(super) fn cmd_operation(args: &[String]) -> ExitCode {
    let Some(flags) = parse_operation_args(args) else {
        eprintln!("{BEGIN_USAGE}\n{END_USAGE}");
        return ExitCode::Usage;
    };
    let get = |key| flags.get(key).copied();
    let is_begin = args[1] == "begin";
    let common = if is_begin {
        git_common_dir_in(Path::new(get("--worktree").unwrap()))
    } else {
        git_common_dir()
    };
    let common = match common {
        Ok(path) => path,
        Err(error) => {
            eprintln!("gal usage: {error}");
            return ExitCode::Error;
        }
    };
    if is_begin {
        let invocation = get("--invocation").map(str::to_owned).unwrap_or_else(|| {
            format!(
                "{}-{}",
                get("--run").unwrap(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_nanos()
            )
        });
        let input = operation_begin_input(&flags, invocation);
        match crate::commands::report_capture::begin(&common, input) {
            Ok(outcome) => {
                let binding_digest =
                    digest_bytes(&serde_json::to_vec(&outcome.binding).unwrap_or_default());
                println!(
                    "operation_id: {}\nbinding: {}\nbinding_digest: {}",
                    outcome.operation_id, outcome.binding, binding_digest
                );
                ExitCode::Success
            }
            Err(error) => {
                eprintln!("gal usage: {error}");
                ExitCode::Error
            }
        }
    } else {
        let op = get("--operation").unwrap();
        match crate::commands::report_capture::end(
            &common,
            op,
            get("--status").unwrap(),
            get("--plan").map(Path::new),
            get("--reason"),
        ) {
            Ok(()) => {
                println!("terminal_operation_id: {op}");
                ExitCode::Success
            }
            Err(error) => {
                eprintln!("gal usage: {error}");
                ExitCode::Error
            }
        }
    }
}

/// Rebuilds a snapshot from its stored evidence on the production report path. A snapshot
/// that cannot be rebuilt yields `None`, so the report shows no total for it.
pub(super) fn store_rebuild<'a>(
    store: &'a UsageStore,
    run_id: &'a str,
) -> impl Fn(&UsageSnapshot) -> Option<Reconciliation> + 'a {
    move |snapshot| {
        store
            .rebuild_reconciliation(run_id, &snapshot.snapshot_id)
            .ok()
    }
}

/// Parses `usage report` and its options. `args[0]` is the command name.
pub(crate) fn parse_request(args: &[String]) -> Result<Request, String> {
    if args.get(1).map(String::as_str) != Some("report") {
        return Err(USAGE.to_owned());
    }
    let mut run_id: Option<String> = None;
    let mut snapshot_id: Option<String> = None;
    let mut assessment_id: Option<String> = None;
    let mut json = false;
    let mut rest = args[2..].iter();
    while let Some(flag) = rest.next() {
        let slot = match flag.as_str() {
            "--json" => {
                json = true;
                continue;
            }
            "--run" => &mut run_id,
            "--snapshot" => &mut snapshot_id,
            "--assessment" => &mut assessment_id,
            other => return Err(format!("unknown option `{other}`. {USAGE}")),
        };
        let value = rest
            .next()
            .ok_or_else(|| format!("`{flag}` needs a value. {USAGE}"))?;
        if slot.replace(value.clone()).is_some() {
            return Err(format!("`{flag}` is given more than once"));
        }
    }
    let run_id = run_id.ok_or_else(|| format!("`--run` is required. {USAGE}"))?;
    Ok(Request {
        run_id,
        snapshot_id,
        assessment_id,
        json,
    })
}

/// Builds the report and writes it. Text or one JSON document goes to `out`,
/// and every diagnostic goes to `err`.
pub(super) fn execute(
    store: &UsageStore,
    request: &Request,
    rebuild: &dyn Fn(&UsageSnapshot) -> Option<Reconciliation>,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> ExitCode {
    let orchestrator = orchestrator_view(&request.run_id);
    let mut document = match build_document(store, request, rebuild) {
        Ok(document) => document,
        Err(error) => {
            // The binding line stays visible when the run has no snapshot to report.
            if let Some(view) = orchestrator.as_ref().filter(|_| !request.json) {
                let _ = writeln!(out, "{}", view.text());
            }
            let (message, code) = match error {
                ReportError::Usage(message) => (message, ExitCode::Usage),
                ReportError::Integrity(message) => (message, ExitCode::Error),
            };
            let _ = writeln!(err, "gal usage: {message}");
            return code;
        }
    };
    document.orchestrator = orchestrator;
    let rendered = if request.json {
        match serde_json::to_string_pretty(&document_value(&document)) {
            Ok(text) => format!("{text}\n"),
            Err(error) => {
                let _ = writeln!(err, "gal usage: cannot encode the report: {error}");
                return ExitCode::Error;
            }
        }
    } else {
        render_text(&document)
    };
    if out.write_all(rendered.as_bytes()).is_err() {
        return ExitCode::Error;
    }
    ExitCode::Success
}
