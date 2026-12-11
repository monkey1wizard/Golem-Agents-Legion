use super::*;

pub(super) const COLLECT_USAGE: &str =
    "usage: gal usage collect --run <run-id> --binding <path> [--rates <path>]";

/// Parsed `gal usage collect` options.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CollectRequest {
    pub(crate) run_id: String,
    /// Binding file. When absent, collection reads the binding that the run's preflight recorded.
    pub(crate) binding_path: Option<PathBuf>,
    pub(crate) rates_path: Option<PathBuf>,
}

/// Parses `usage collect` and its options. `args[0]` is the command name.
pub(crate) fn parse_collect_request(args: &[String]) -> Result<CollectRequest, String> {
    if args.get(1).map(String::as_str) != Some("collect") {
        return Err(COLLECT_USAGE.to_owned());
    }
    let mut run_id: Option<String> = None;
    let mut binding_path: Option<String> = None;
    let mut rates_path: Option<String> = None;
    let mut rest = args[2..].iter();
    while let Some(flag) = rest.next() {
        let slot = match flag.as_str() {
            "--run" => &mut run_id,
            "--binding" => &mut binding_path,
            "--rates" => &mut rates_path,
            other => return Err(format!("unknown option `{other}`. {COLLECT_USAGE}")),
        };
        let value = rest
            .next()
            .ok_or_else(|| format!("`{flag}` needs a value. {COLLECT_USAGE}"))?;
        if slot.replace(value.clone()).is_some() {
            return Err(format!("`{flag}` is given more than once"));
        }
    }
    Ok(CollectRequest {
        run_id: run_id.ok_or_else(|| format!("`--run` is required. {COLLECT_USAGE}"))?,
        binding_path: binding_path.map(PathBuf::from),
        rates_path: rates_path.map(PathBuf::from),
    })
}

/// Handler for `gal usage collect`. Reads the bound native source and appends what is new.
pub(super) fn cmd_collect(args: &[String]) -> ExitCode {
    let request = match parse_collect_request(args) {
        Ok(request) => request,
        Err(message) => {
            eprintln!("gal usage: {message}");
            return ExitCode::Usage;
        }
    };
    let binding = match read_binding(&request) {
        Ok(binding) => binding,
        Err(message) => {
            eprintln!("gal usage: {message}");
            return ExitCode::Usage;
        }
    };
    let rates = match request.rates_path.as_deref().map(read_rates).transpose() {
        Ok(rates) => rates,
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
    execute_collect(
        &store,
        &request.run_id,
        &binding,
        rates.as_ref(),
        &read_native_page,
        &mut std::io::stdout(),
        &mut std::io::stderr(),
    )
}

pub(super) fn read_binding(request: &CollectRequest) -> Result<Binding, String> {
    let Some(binding_path) = &request.binding_path else {
        return recorded_binding(&request.run_id);
    };
    let bytes = fs::read(binding_path)
        .map_err(|error| format!("cannot read binding `{}`: {error}", binding_path.display()))?;
    parse_binding(&request.run_id, &bytes)
}

/// Builds the orchestrator binding that the run's preflight receipt recorded. It goes through
/// the same validation as a binding file, so the recorded session is checked again here.
pub(super) fn recorded_binding(run_id: &str) -> Result<Binding, String> {
    let record = orchestrator::read_orchestrator_record(run_id)?.ok_or_else(|| {
        format!("run `{run_id}` has no preflight receipt, so no orchestrator binding is recorded. Pass `--binding`")
    })?;
    match record {
        OrchestratorRecord::Bound(recorded) => {
            let value = json!({
                "run": {
                    "version": RUN_MANIFEST_VERSION,
                    "run_id": run_id,
                    "canonical_worktree": recorded.canonical_worktree,
                    "plan_scope": recorded.plan_scope,
                    "host_session": recorded.host_session,
                    "host_window": null,
                },
                "host_session": recorded.host_session,
                "billing_mode": ORCHESTRATOR_BILLING_MODE,
                "role": { "kind": "orchestrator" },
                "window": { "started_at": recorded.window_started_at },
            });
            parse_binding(run_id, value.to_string().as_bytes())
        }
        OrchestratorRecord::Unavailable { reason } => Err(format!(
            "run `{run_id}` has no bound orchestrator, because {reason}. Pass `--binding` to collect from a binding file"
        )),
    }
}

pub(super) fn read_rates(path: &Path) -> Result<RateSet, String> {
    let bytes = fs::read(path)
        .map_err(|error| format!("cannot read rates `{}`: {error}", path.display()))?;
    RateSet::parse(&bytes)
        .map_err(|error| format!("rate set `{}` is rejected: {error}", path.display()))
}

/// Reads one native page of the bound session, through the same identity checks as dispatch.
pub(super) fn read_native_page(
    binding: &Binding,
    cursor: Option<&HostUsageCursor>,
) -> Result<HostUsagePage, HostUsageError> {
    let home = dirs::home_dir()
        .ok_or_else(|| HostUsageError::Io("the home directory is unknown".to_owned()))?;
    read_native_page_in(&home, binding, cursor)
}

/// Reads one native page of the bound session under `home`.
pub(super) fn read_native_page_in(
    home: &Path,
    binding: &Binding,
    cursor: Option<&HostUsageCursor>,
) -> Result<HostUsagePage, HostUsageError> {
    collect_host_usage(
        &binding.reference,
        &binding.role,
        Path::new(&binding.workdir),
        &HostRoots::from_env(home),
        &binding.window,
        cursor,
    )
}

/// Builds the collection and writes it. Text goes to `out`, and every diagnostic goes to `err`.
pub(super) fn execute_collect(
    store: &UsageStore,
    run_id: &str,
    binding: &Binding,
    rates: Option<&RateSet>,
    read_page: &dyn Fn(&Binding, Option<&HostUsageCursor>) -> Result<HostUsagePage, HostUsageError>,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> ExitCode {
    let report = match collect_run(store, run_id, binding, rates, read_page) {
        Ok(report) => report,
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
        .write_all(render_collection(&report).as_bytes())
        .is_err()
    {
        return ExitCode::Error;
    }
    ExitCode::Success
}

/// Reads the source, merges the result with what the run already holds, and publishes
/// a snapshot only when the merged set is not empty. Nothing is published when a read fails.
pub(super) fn collect_run(
    store: &UsageStore,
    run_id: &str,
    binding: &Binding,
    rates: Option<&RateSet>,
    read_page: &dyn Fn(&Binding, Option<&HostUsageCursor>) -> Result<HostUsagePage, HostUsageError>,
) -> Result<CollectionReport, ReportError> {
    let read = read_source(binding, read_page)?;
    let evidence = usage_capture::read_run_evidence(store, run_id).map_err(capture_error)?;
    // Only observations that a host binding wrote are compared. An automatic attempt capture
    // keeps its own identifier and never blocks an orchestrator collection on the same run.
    if let Some((id, _)) = evidence.observations.iter().find(|(id, record)| {
        is_binding_observation_id(id) && !same_run_identity(&record.observation.identity, binding)
    }) {
        return Err(ReportError::Usage(format!(
            "run `{run_id}` already holds observation `{id}` from another binding, and a run cannot be rebound"
        )));
    }

    let mut merged = evidence.observations;
    let mut new_observations = 0;
    for observation in &read.observations {
        let record = ObservationRecord {
            observation_id: observation.observation_id.clone(),
            observation: fill_host_identity(binding, &observation.observation),
        };
        match merged.entry(observation.observation_id.clone()) {
            Entry::Vacant(slot) => {
                slot.insert(record);
                new_observations += 1;
            }
            Entry::Occupied(known) => {
                // A row published before the fill holds the unfilled read, so either form matches.
                let unfilled = ObservationRecord {
                    observation_id: observation.observation_id.clone(),
                    observation: observation.observation.clone(),
                };
                if known.get() != &record && known.get() != &unfilled {
                    return Err(ReportError::Integrity(format!(
                        "observation `{}` changed after it was published",
                        observation.observation_id
                    )));
                }
            }
        }
    }
    let run_observations = merged.len();

    let rate_digests = evidence.rate_set_digests;
    let (rate_digest, rate_source) = match (rates, rate_digests.len()) {
        (Some(rates), _) => (Some(rates.digest().to_owned()), "supplied"),
        (None, 0) => (None, "none recorded"),
        (None, 1) => (rate_digests.iter().next().cloned(), "reused"),
        (None, _) => {
            return Err(ReportError::Usage(format!(
                "run `{run_id}` holds several rate sets, so pass --rates to choose one"
            )))
        }
    };

    let snapshot = if merged.is_empty() {
        None
    } else {
        let now = usage_capture::unix_ms_now();
        // A replay keeps the cutoff it was first published with, so identical input adds no bytes.
        let cutoff_unix_ms = match (new_observations, evidence.cutoff_unix_ms) {
            (0, Some(known)) => known,
            (_, Some(known)) => known.max(now),
            (_, None) => now,
        };
        let (snapshot_id, publication) = usage_capture::publish_snapshot(
            store,
            run_id,
            cutoff_unix_ms,
            merged.into_values().collect(),
            evidence.intervals,
            rate_digest.clone(),
        )
        .map_err(capture_error)?;
        let state = match publication {
            Publication::Published => "published",
            Publication::Replayed => "replayed",
        };
        Some((snapshot_id, state))
    };
    let priced = match rates {
        Some(rates) => price_observations(binding, rates, &read.observations)?,
        None => Vec::new(),
    };
    let quota = collect_quota_text(store, binding, &read);

    Ok(CollectionReport {
        run_id: run_id.to_owned(),
        source: format!(
            "{}:{}",
            binding.reference.host.as_str(),
            binding.reference.reference
        ),
        role: role_name(&binding.role),
        read,
        new_observations,
        run_observations,
        snapshot,
        rate_digest,
        rate_source,
        priced,
        quota,
    })
}

/// Billing mode of a child binding that a host close builds. A close carries no rate set, so
/// the binding prices nothing.
pub(super) const CHILD_BILLING_MODE: &str = "unspecified";

/// One verified host child session and the run it belongs to.
pub(crate) struct ChildSession<'a> {
    pub(crate) run_id: &'a str,
    pub(crate) plan_scope: &'a str,
    pub(crate) canonical_worktree: &'a str,
    pub(crate) attempt_id: &'a str,
    /// Task and phase of the host manifest attempt. They fill the child observations that name none.
    pub(crate) task_id: &'a str,
    pub(crate) phase: &'a str,
    /// Start of the host manifest attempt. The window opens here.
    pub(crate) started_at: &'a str,
    pub(crate) session_reference: &'a str,
    /// Home that the close verified the session under. The collector reads the same home.
    pub(crate) home: &'a Path,
}

/// Collects the bounded usage of one verified host child session into its run, using the same
/// collector as `gal usage collect`. The binding names the host manifest attempt id. Returns the
/// number of observations that this collection added.
pub(crate) fn collect_child_attempt(
    common_dir: &Path,
    session: &ChildSession<'_>,
) -> Result<usize, String> {
    let reference = HostSessionRef::parse(session.session_reference).map_err(|error| {
        format!(
            "host session `{}` is invalid: {error}",
            session.session_reference
        )
    })?;
    let identity = RunIdentity {
        version: RUN_MANIFEST_VERSION,
        run_id: session.run_id.to_owned(),
        canonical_worktree: session.canonical_worktree.to_owned(),
        plan_scope: session.plan_scope.to_owned(),
        host_session: Some(session.session_reference.to_owned()),
        host_window: None,
    };
    let binding = Binding {
        identity_digest: identity.digest().map_err(|error| error.to_string())?,
        reference,
        role: HostUsageRole::Child {
            attempt_id: session.attempt_id.to_owned(),
        },
        window: UsageWindow::starting_at(session.started_at)
            .map_err(|error| format!("window is invalid: {error}"))?,
        cursor: None,
        billing_mode: CHILD_BILLING_MODE.to_owned(),
        workdir: session.canonical_worktree.to_owned(),
        identity,
        task_id: Some(session.task_id.to_owned()),
        phase: Some(session.phase.to_owned()),
    };
    let store = UsageStore::open(common_dir).map_err(|error| error.to_string())?;
    let read_page = |binding: &Binding, cursor: Option<&HostUsageCursor>| {
        read_native_page_in(session.home, binding, cursor)
    };
    let report = collect_run(&store, session.run_id, &binding, None, &read_page).map_err(
        |error| match error {
            ReportError::Usage(message) | ReportError::Integrity(message) => message,
        },
    )?;
    Ok(report.new_observations)
}

/// Stores the quota of the source read against the child attempt it belongs to. The
/// orchestrator has no attempt, so its quota stays unavailable with the reason.
pub(super) fn collect_quota_text(
    store: &UsageStore,
    binding: &Binding,
    read: &SourceRead,
) -> String {
    let attempt_id = match &binding.role {
        HostUsageRole::Child { attempt_id } => Some(attempt_id.as_str()),
        HostUsageRole::Orchestrator => None,
    };
    let snapshot = usage_capture::capture_quota(store, &binding.identity, attempt_id, &read.quota);
    let observation = match &read.quota {
        DispatchQuota::Collected { observations } => observations.last(),
        DispatchQuota::NotAttempted | DispatchQuota::UnknownScope { .. } => None,
    };
    usage_capture::quota_text(&snapshot, observation)
}
