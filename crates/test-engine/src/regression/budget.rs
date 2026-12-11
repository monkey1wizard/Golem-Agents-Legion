//! The capacity that regression units share: the slots of a run, the demand of one unit, the
//! scheduler, and the lock on a shared Cargo target directory.

use crate::operation_record::{operation_parse_json, operation_sha256};
use pipeline::support::receipt_path::resolve_receipt_path;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::Instant;

pub const REGRESSION_STOP_MS: u64 = 295_000;
pub const REGRESSION_DEADLINE_MS: u64 = 300_000;

#[derive(Clone)]
pub struct TestDemand {
    // Read only by RegressionBudget::validate, which stays because the name validate has other definitions in the workspace, and the caller scan refuses a task diff that deletes a function with a non-unique name.
    #[allow(dead_code)]
    duration_ms: Option<u64>,
    cpu: u64,
    memory_mib: u64,
    heavy: bool,
    conflicts: BTreeSet<String>,
}

impl Default for TestDemand {
    fn default() -> Self {
        Self {
            duration_ms: None,
            cpu: 1,
            memory_mib: 512,
            heavy: false,
            conflicts: BTreeSet::new(),
        }
    }
}

#[derive(Default)]
// Stays because its only function, parse, has a name with other definitions in the workspace, and the caller scan refuses a task diff that deletes a function with a non-unique name.
#[allow(dead_code)]
pub struct TestResources {
    // Isolated cases must declare conflicts for shared ports and writable paths
    // outside the per-case directories.
    isolated: bool,
    cases: BTreeMap<String, TestDemand>,
    programs: BTreeMap<String, TestDemand>,
}

impl TestResources {
    // Stays because the name is not unique in the workspace, and the caller scan refuses a task diff that adds, changes or deletes a function with a non-unique name, so a rename or removal is not possible here.
    #[allow(dead_code)]
    fn parse(block: &str) -> Result<Self, String> {
        let declaration = crate::cargo_test_commands::task_commands(block, "Test Resources");
        let declaration = declaration.join("\n");
        let declaration = declaration.trim();
        if declaration.is_empty() {
            return Ok(Self::default());
        }
        if declaration == "isolated" {
            return Ok(Self {
                isolated: true,
                ..Self::default()
            });
        }
        let invalid = || "scope-gap: invalid Test Resources declaration".to_owned();
        let value = operation_parse_json(declaration.as_bytes()).map_err(|_| invalid())?;
        let fields = value.as_object().ok_or_else(invalid)?;
        if fields
            .keys()
            .any(|key| !matches!(key.as_str(), "isolated" | "cases" | "programs"))
        {
            return Err(invalid());
        }
        let demands = |field, opaque| -> Result<BTreeMap<String, TestDemand>, String> {
            let Some(entries) = fields.get(field) else {
                return Ok(BTreeMap::new());
            };
            entries
                .as_object()
                .ok_or_else(invalid)?
                .iter()
                .map(|(name, value)| Ok((name.clone(), TestDemand::parse(value, opaque)?)))
                .collect()
        };
        Ok(Self {
            isolated: fields
                .get("isolated")
                .map_or(Ok(false), |value| value.as_bool().ok_or_else(invalid))?,
            cases: demands("cases", false)?,
            programs: demands("programs", true)?,
        })
    }
}

impl TestDemand {
    // Stays because the name is not unique in the workspace, and the caller scan refuses a task diff that adds, changes or deletes a function with a non-unique name, so a rename or removal is not possible here.
    #[allow(dead_code)]
    fn parse(value: &serde_json::Value, opaque: bool) -> Result<Self, String> {
        let invalid = || "scope-gap: invalid Test Resources estimate or conflict key".to_owned();
        let fields = value.as_object().ok_or_else(invalid)?;
        if fields.keys().any(|key| {
            !matches!(
                key.as_str(),
                "duration_ms" | "cpu" | "memory_mib" | "heavy" | "conflicts"
            )
        }) {
            return Err(invalid());
        }
        let quantity = |key| {
            fields
                .get(key)
                .map(|value| value.as_u64().filter(|n| *n > 0).ok_or_else(invalid))
                .transpose()
        };
        let duration_ms = quantity("duration_ms")?;
        let cpu = quantity("cpu")?;
        let memory_mib = quantity("memory_mib")?;
        let heavy = fields
            .get("heavy")
            .map(|value| value.as_bool().ok_or_else(invalid))
            .transpose()?;
        if opaque
            && (duration_ms.is_none() || cpu.is_none() || memory_mib.is_none() || heavy.is_none())
        {
            return Err(
                "scope-gap: opaque program requires duration, CPU, memory and heavy-test estimates"
                    .into(),
            );
        }
        let conflicts = fields
            .get("conflicts")
            .map(|value| {
                value
                    .as_array()
                    .ok_or_else(invalid)?
                    .iter()
                    .map(|key| {
                        key.as_str()
                            .filter(|key| !key.trim().is_empty() && *key == key.trim())
                            .map(str::to_owned)
                            .ok_or_else(invalid)
                    })
                    .collect::<Result<BTreeSet<_>, _>>()
            })
            .transpose()?
            .unwrap_or_default();
        let defaults = Self::default();
        Ok(Self {
            duration_ms,
            cpu: cpu.unwrap_or(defaults.cpu),
            memory_mib: memory_mib.unwrap_or(defaults.memory_mib),
            heavy: heavy.unwrap_or(defaults.heavy),
            conflicts,
        })
    }
}

/// How a budget holds the slot locks of its capacity directory.
enum BudgetSlots {
    /// Every slot, held from the acquire until the budget drops. A build uses this.
    All(#[allow(dead_code)] Vec<std::fs::File>),
    /// One open file per slot. A job takes a file out, locks it for its own run, and puts it
    /// back. Taking the file out keeps two jobs of this process off the same slot, which a file
    /// lock alone does not do on every platform.
    PerJob(std::sync::Mutex<Vec<Option<std::fs::File>>>),
    /// The single lock of the old same-run budget.
    Lease(#[allow(dead_code)] std::fs::File),
}

pub struct RegressionBudget {
    pub cpu: u64,
    memory_mib: u64,
    slots: BudgetSlots,
    wait_announced: std::sync::atomic::AtomicBool,
    job_wait_ms: std::sync::atomic::AtomicU64,
}

/// One slot held by one job. Dropping it frees the slot for every run on the machine.
pub struct BudgetJobSlot<'a> {
    budget: &'a RegressionBudget,
    slot: usize,
    file: Option<std::fs::File>,
}

impl Drop for BudgetJobSlot<'_> {
    fn drop(&mut self) {
        let (Some(file), BudgetSlots::PerJob(pool)) = (self.file.take(), &self.budget.slots) else {
            return;
        };
        let _ = fs2::FileExt::unlock(&file);
        let mut pool = pool
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        pool[self.slot] = Some(file);
    }
}

type CapacityScope = crate::capacity::CapacityScope;
type TestRunCapacity = crate::capacity::TestRunCapacity;

impl RegressionBudget {
    /// The frozen capacity of the run that `scope` belongs to.
    fn engine_budget_capacity(scope: &CapacityScope) -> Result<TestRunCapacity, String> {
        scope.machine_capacity_frozen(crate::capacity::load_test_run_config)
    }

    fn engine_budget_open(scope: &CapacityScope, slot: u64) -> Result<std::fs::File, String> {
        std::fs::create_dir_all(&scope.dir).map_err(|e| e.to_string())?;
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(crate::capacity::machine_capacity_slot_path(
                &scope.dir, slot,
            ))
            .map_err(|e| e.to_string())
    }

    fn engine_budget_report(scope: &CapacityScope, capacity: TestRunCapacity) {
        eprintln!(
            "TEST_RUN_CAPACITY: unit_capacity={} unit_capacity_source={} memory_mib={} memory_mib_source={} scope={} scope_reason={}",
            capacity.cpu,
            capacity.cpu_source,
            capacity.memory_mib,
            capacity.memory_source,
            scope.scope,
            scope.reason
        );
    }

    /// Sizes the capacity from the machine config and the CPU count, then takes every slot
    /// through `engine_budget_acquire_with`. A malformed config is an error, and no lock is
    /// taken.
    pub fn engine_budget_acquire(
        scope: &CapacityScope,
        wait_ms: &std::sync::atomic::AtomicU64,
    ) -> Result<Self, String> {
        Self::engine_budget_acquire_with(scope, wait_ms, Self::engine_budget_capacity(scope)?)
    }

    /// Takes every slot of the capacity directory for a build, in slot-number order, waiting
    /// behind any holder. The fixed order keeps two builds from holding half of the slots each.
    /// Time spent waiting is added to `wait_ms`. When a slot is held, a
    /// `TEST_RUN_WAIT: capacity budget` line goes to stderr before the wait blocks. Each acquire
    /// reports its capacity, the source of both values and the scope on stderr.
    pub fn engine_budget_acquire_with(
        scope: &CapacityScope,
        wait_ms: &std::sync::atomic::AtomicU64,
        capacity: TestRunCapacity,
    ) -> Result<Self, String> {
        let count = crate::capacity::machine_capacity_slots(capacity);
        let started = Instant::now();
        let mut announced = false;
        let mut held = Vec::new();
        for slot in 0..count {
            let file = Self::engine_budget_open(scope, slot)?;
            if fs2::FileExt::try_lock_exclusive(&file).is_err() {
                if !announced {
                    eprintln!("TEST_RUN_WAIT: capacity budget");
                    announced = true;
                }
                fs2::FileExt::lock_exclusive(&file).map_err(|e| e.to_string())?;
            }
            held.push(file);
        }
        wait_ms.fetch_add(
            started.elapsed().as_millis() as u64,
            std::sync::atomic::Ordering::Relaxed,
        );
        Self::engine_budget_report(scope, capacity);
        Ok(Self {
            cpu: capacity.cpu,
            memory_mib: capacity.memory_mib,
            slots: BudgetSlots::All(held),
            wait_announced: std::sync::atomic::AtomicBool::new(announced),
            job_wait_ms: std::sync::atomic::AtomicU64::new(0),
        })
    }

    /// Sizes the capacity like `engine_budget_acquire` and opens the slots for jobs.
    pub fn engine_budget_jobs(scope: &CapacityScope) -> Result<Self, String> {
        Self::engine_budget_jobs_with(scope, Self::engine_budget_capacity(scope)?)
    }

    /// Opens the slots of the capacity directory without locking one. Each job then takes one
    /// slot through `engine_budget_job_slot`, so other runs on the machine use the slots that
    /// this run leaves free.
    pub fn engine_budget_jobs_with(
        scope: &CapacityScope,
        capacity: TestRunCapacity,
    ) -> Result<Self, String> {
        let count = crate::capacity::machine_capacity_slots(capacity);
        let files = (0..count)
            .map(|slot| Self::engine_budget_open(scope, slot).map(Some))
            .collect::<Result<Vec<_>, _>>()?;
        Self::engine_budget_report(scope, capacity);
        Ok(Self {
            cpu: capacity.cpu,
            memory_mib: capacity.memory_mib,
            slots: BudgetSlots::PerJob(std::sync::Mutex::new(files)),
            wait_announced: std::sync::atomic::AtomicBool::new(false),
            job_wait_ms: std::sync::atomic::AtomicU64::new(0),
        })
    }

    /// Takes one free slot for one job, polling until a slot is free. The caller takes the slot
    /// before the job's own time limit starts. A budget that already holds every slot gives
    /// `None`. The first wait of a budget prints `TEST_RUN_WAIT: capacity budget` on stderr.
    pub fn engine_budget_job_slot(&self) -> Option<BudgetJobSlot<'_>> {
        let BudgetSlots::PerJob(pool) = &self.slots else {
            return None;
        };
        let started = Instant::now();
        loop {
            {
                let mut pool = pool
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                for slot in 0..pool.len() {
                    let Some(file) = pool[slot].take() else {
                        continue;
                    };
                    if fs2::FileExt::try_lock_exclusive(&file).is_ok() {
                        self.job_wait_ms.fetch_max(
                            started.elapsed().as_millis() as u64,
                            std::sync::atomic::Ordering::Relaxed,
                        );
                        return Some(BudgetJobSlot {
                            budget: self,
                            slot,
                            file: Some(file),
                        });
                    }
                    pool[slot] = Some(file);
                }
            }
            if !self
                .wait_announced
                .swap(true, std::sync::atomic::Ordering::Relaxed)
            {
                eprintln!("TEST_RUN_WAIT: capacity budget");
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
    }

    /// The longest time one job of this budget waited for a slot, in milliseconds. Jobs wait at
    /// the same time, so the sum of their waits would count the same period more than once.
    pub fn engine_budget_job_wait_ms(&self) -> u64 {
        self.job_wait_ms.load(std::sync::atomic::Ordering::Relaxed)
    }

    // Stays because the name is not unique in the workspace, and the caller scan refuses a task diff that adds, changes or deletes a function with a non-unique name, so a rename or removal is not possible here.
    #[allow(dead_code)]
    fn acquire(root: &Path, source: &Path, run: &str) -> Result<Self, String> {
        let directory = root.join(resolve_receipt_path(Some(source), None, "")?);
        std::fs::create_dir_all(&directory).map_err(|e| e.to_string())?;
        let path = directory.join(format!(
            "regression-capacity-{}.lock",
            operation_sha256(run.as_bytes())
        ));
        let lease = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)
            .map_err(|e| e.to_string())?;
        fs2::FileExt::try_lock_exclusive(&lease).map_err(|e| {
            format!("same-run regression capacity is held by another coordinator: {e}")
        })?;
        let cpu = std::thread::available_parallelism().map_or(1, |n| n.get().min(3)) as u64;
        Ok(Self {
            cpu,
            memory_mib: 1536,
            slots: BudgetSlots::Lease(lease),
            wait_announced: std::sync::atomic::AtomicBool::new(false),
            job_wait_ms: std::sync::atomic::AtomicU64::new(0),
        })
    }

    // Stays because the name is not unique in the workspace, and the caller scan refuses a task diff that adds, changes or deletes a function with a non-unique name, so a rename or removal is not possible here.
    #[allow(dead_code)]
    fn validate(&self, unit: &BoundedTestUnit, history: &BTreeSet<String>) -> Result<(), String> {
        let demand = &unit.demand;
        let label = unit.argv.join(" ");
        if demand
            .duration_ms
            .is_some_and(|ms| ms >= REGRESSION_STOP_MS)
            || unit.binding["authority"]["acceptance_sha256"]
                .as_str()
                .is_some_and(|digest| history.contains(digest))
        {
            return Err(format!(
                "scope-gap: test unit reaches the {REGRESSION_STOP_MS} ms stop budget: {label}"
            ));
        }
        if demand.cpu > self.cpu || demand.memory_mib > self.memory_mib {
            return Err(format!(
                "scope-gap: test unit exceeds run capacity: {label}"
            ));
        }
        Ok(())
    }

    fn blocked_by(
        &self,
        unit: &BoundedTestUnit,
        active: &[&BoundedTestUnit],
    ) -> Option<&'static str> {
        if active.is_empty() {
            return None;
        }
        let demand = &unit.demand;
        if !unit.isolated || active.iter().any(|other| !other.isolated) {
            return Some("shared test resources");
        }
        if active
            .iter()
            .any(|other| !demand.conflicts.is_disjoint(&other.demand.conflicts))
        {
            return Some("test resource conflict");
        }
        if demand.heavy && active.iter().any(|other| other.demand.heavy) {
            return Some("heavy-test capacity");
        }
        if demand.cpu + active.iter().map(|other| other.demand.cpu).sum::<u64>() > self.cpu {
            return Some("CPU capacity");
        }
        if demand.memory_mib
            + active
                .iter()
                .map(|other| other.demand.memory_mib)
                .sum::<u64>()
            > self.memory_mib
        {
            return Some("memory capacity");
        }
        None
    }
}

// The engine build still constructs this struct, but the fields program, program_sha256, cwd, environment and case have no reader since the old loop was removed. Dropping them needs an edit to test_engine_build.rs, which is outside this task allowlist.
#[allow(dead_code)]
pub struct BoundedTestUnit {
    pub binding: serde_json::Value,
    pub program: PathBuf,
    pub program_sha256: String,
    pub cwd: PathBuf,
    pub argv: Vec<String>,
    pub environment: Vec<(std::ffi::OsString, std::ffi::OsString)>,
    pub case: Option<String>,
    pub demand: TestDemand,
    pub isolated: bool,
}

pub fn set_regression_env(
    environment: &mut Vec<(std::ffi::OsString, std::ffi::OsString)>,
    name: &str,
    value: impl Into<std::ffi::OsString>,
) {
    environment.retain(|(key, _)| {
        if cfg!(windows) {
            !key.to_string_lossy().eq_ignore_ascii_case(name)
        } else {
            key != name
        }
    });
    environment.push((name.into(), value.into()));
}

pub fn isolate_regression_case(
    attempt: &Path,
    environment: &mut Vec<(std::ffi::OsString, std::ffi::OsString)>,
) -> Result<(), String> {
    if let Some(home) = dirs::home_dir() {
        for (name, directory) in [("CARGO_HOME", ".cargo"), ("RUSTUP_HOME", ".rustup")] {
            if !environment
                .iter()
                .any(|(key, _)| key.eq_ignore_ascii_case(name))
            {
                set_regression_env(environment, name, home.join(directory));
            }
        }
    }
    for (directory, variables) in [
        ("home", &["HOME", "USERPROFILE"][..]),
        ("temp", &["TMP", "TEMP", "TMPDIR"]),
        ("target", &["CARGO_TARGET_DIR"]),
        ("config", &["APPDATA", "XDG_CONFIG_HOME"]),
        ("cache", &["LOCALAPPDATA", "XDG_CACHE_HOME"]),
        ("data", &["XDG_DATA_HOME"]),
        ("state", &["XDG_STATE_HOME"]),
    ] {
        let path = attempt.join(directory);
        std::fs::create_dir(&path).map_err(|e| e.to_string())?;
        for variable in variables {
            set_regression_env(environment, variable, path.as_os_str());
        }
    }
    Ok(())
}

pub fn schedule_regression_units(
    budget: &RegressionBudget,
    units: &[(&str, BoundedTestUnit)],
    // Called on the scheduler thread for each unit, in admission order, before
    // its worker starts.
    mut admit: impl FnMut(usize),
    execute: impl Fn(usize) -> Result<PathBuf, String> + Sync,
) -> Result<Vec<Result<PathBuf, String>>, String> {
    println!(
        "REGRESSION CAPACITY: slots={} estimated_cpu={} estimated_memory_mib={} heavy=1",
        budget.cpu, budget.cpu, budget.memory_mib
    );
    let queued_at = Instant::now();
    std::thread::scope(|scope| {
        let (send, receive) = std::sync::mpsc::channel();
        let mut pending: BTreeSet<_> = (0..units.len()).collect();
        let mut waiting = BTreeSet::new();
        let mut active = BTreeMap::new();
        let mut paths: Vec<Option<Result<PathBuf, String>>> =
            (0..units.len()).map(|_| None).collect();
        while !pending.is_empty() || !active.is_empty() {
            loop {
                let running: Vec<_> = active.values().copied().collect();
                let next = pending.iter().copied().find(|&index| {
                    let unit = &units[index].1;
                    let Some(reason) = budget.blocked_by(unit, &running) else {
                        return true;
                    };
                    if waiting.insert(index) {
                        println!("REGRESSION QUEUED: {} reason={reason}", unit.argv.join(" "));
                    }
                    false
                });
                let Some(index) = next else {
                    break;
                };
                pending.remove(&index);
                let unit = &units[index].1;
                active.insert(index, unit);
                println!(
                    "REGRESSION ADMITTED: {} active={} estimated_cpu={} estimated_memory_mib={} heavy={} queue_ms={}",
                    unit.argv.join(" "),
                    active.len(),
                    active.values().map(|unit| unit.demand.cpu).sum::<u64>(),
                    active
                        .values()
                        .map(|unit| unit.demand.memory_mib)
                        .sum::<u64>(),
                    active.values().filter(|unit| unit.demand.heavy).count(),
                    queued_at.elapsed().as_millis()
                );
                let send = send.clone();
                let execute = &execute;
                admit(index);
                scope.spawn(move || {
                    let result =
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| execute(index)))
                            .unwrap_or_else(|_| Err("bounded regression worker panicked".into()));
                    let _ = send.send((index, result));
                });
            }
            let (index, result) = receive.recv().map_err(|e| e.to_string())?;
            active.remove(&index);
            paths[index] = Some(result);
        }
        paths
            .into_iter()
            .map(|path| path.ok_or_else(|| "bounded regression unit was not scheduled".into()))
            .collect()
    })
}

pub const BOUNDED_TARGET_PATH_LIMIT: usize = 100;

/// Build slot of a shared bounded regression target. Baseline units run after
/// the Acceptance build, and Cargo names test executables by a hash relative to
/// the workspace root, so the two checkouts need separate targets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BoundedTargetSlot {
    Head,
    Base,
}

impl BoundedTargetSlot {
    fn name(self) -> &'static str {
        match self {
            Self::Head => "head",
            Self::Base => "base",
        }
    }

    /// Number of the slot in lock order: slot 0 is Base and slot 1 is Head.
    pub fn slot_number(self) -> usize {
        match self {
            Self::Base => 0,
            Self::Head => 1,
        }
    }
}

/// Cargo target directory for one bounded regression slot. The directory is
/// stable across tested commits, so Cargo fingerprints rebuild only changed
/// crates. The plan pipeline directory is kept while the absolute path stays
/// short enough for the MSVC linker. A longer path moves under the temporary
/// directory at a name derived from the canonical worktree path and the slot.
/// Callers must hold [`lock_regression_target`] for the whole build, test run
/// and cleanup that use the directory.
#[cfg(any(test, feature = "test-support"))]
pub fn bounded_cargo_target_dir(
    root: &Path,
    _canonical_root: &Path,
    source: &Path,
    slot: BoundedTargetSlot,
    temp_root: &Path,
) -> Result<PathBuf, String> {
    let scope = dispatch::dispatch::plan_scope_from_prompt(source)?;
    Ok(dispatch::dispatch::plan_slot_cargo_target_dir(
        root,
        &scope,
        slot.slot_number(),
        temp_root,
    ))
}

/// Slot directory below an already resolved scope directory, with the same
/// short-path rule as [`bounded_cargo_target_dir`].
pub fn bounded_slot_dir_in_scope(
    scope_dir: &Path,
    canonical_root: &Path,
    slot: BoundedTargetSlot,
    temp_root: &Path,
) -> PathBuf {
    let preferred = scope_dir.join(format!("cargo-target-{}", slot.name()));
    if preferred.as_os_str().to_string_lossy().chars().count() <= BOUNDED_TARGET_PATH_LIMIT {
        return preferred;
    }
    let root_text = canonical_root.to_string_lossy();
    let plain_root = match root_text.strip_prefix(r"\\?\UNC\") {
        Some(rest) => format!(r"\\{rest}"),
        None => match root_text.strip_prefix(r"\\?\") {
            Some(rest) if rest.as_bytes().get(1) == Some(&b':') => rest.to_string(),
            _ => root_text.to_string(),
        },
    };
    let digest = operation_sha256(format!("{plain_root}|{}", slot.name()).as_bytes());
    temp_root.join("gal-t").join(&digest[..16])
}

pub const REGRESSION_TARGET_LOCK: &str = ".gal-regression.lock";

/// Exclusive cross-process lease on one shared bounded regression target.
/// The operating system releases the lock when the owning process exits, so
/// a lock file left by a dead process never blocks a later run. The file
/// itself is never deleted.
#[derive(Debug)]
pub struct RegressionTargetLock {
    _file: std::fs::File,
}

pub fn open_regression_target_lock(target_dir: &Path) -> Result<std::fs::File, String> {
    std::fs::create_dir_all(target_dir).map_err(|e| e.to_string())?;
    let path = target_dir.join(REGRESSION_TARGET_LOCK);
    std::fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&path)
        .map_err(|e| format!("open regression target lock {}: {e}", path.display()))
}

/// Take the target lock without waiting. `Ok(None)` means a live process
/// holds it.
pub fn try_lock_regression_target(
    target_dir: &Path,
) -> Result<Option<RegressionTargetLock>, String> {
    let file = open_regression_target_lock(target_dir)?;
    match fs2::FileExt::try_lock_exclusive(&file) {
        Ok(()) => Ok(Some(RegressionTargetLock { _file: file })),
        Err(error) if error.kind() == fs2::lock_contended_error().kind() => Ok(None),
        Err(error) => Err(format!(
            "lock regression target {}: {error}",
            target_dir.display()
        )),
    }
}

/// Take the target lock, queueing behind a live holder instead of failing.
pub fn lock_regression_target(target_dir: &Path) -> Result<RegressionTargetLock, String> {
    if let Some(lock) = try_lock_regression_target(target_dir)? {
        return Ok(lock);
    }
    eprintln!(
        "REGRESSION: waiting for shared Cargo target lock {}",
        target_dir.join(REGRESSION_TARGET_LOCK).display()
    );
    let file = open_regression_target_lock(target_dir)?;
    fs2::FileExt::lock_exclusive(&file)
        .map_err(|e| format!("lock regression target {}: {e}", target_dir.display()))?;
    Ok(RegressionTargetLock { _file: file })
}
