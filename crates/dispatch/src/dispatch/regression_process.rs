use super::*;

/// Resolve `name` to a launchable full path on Windows via `where`, preferring
/// directly-runnable images over shell-script shims.
///
/// `where codex` may return several lines — the extensionless Bash shim, plus
/// `codex.cmd` and `codex.ps1`. We must skip the extensionless shim (Rust
/// cannot exec it) and prefer, in order: `.exe`, `.com`, `.cmd`, `.bat`, `.ps1`.
/// The strongest containment-based kill available for timeout cleanup, ahead
/// of [`kill_process_tree`]'s own kill (which becomes the Windows-only
/// fallback — see `spawn_executor`'s timeout branch).
pub(crate) enum PrimaryTermination {
    #[cfg(target_os = "windows")]
    WindowsJob(windows_containment::JobHandle),
    /// Unix (and any other target): the process-group `kill_process_tree`
    /// already targets via negative PGID is itself the primary termination —
    /// no separate handle is needed.
    #[cfg_attr(target_os = "windows", allow(dead_code))]
    ProcessTree,
}

impl PrimaryTermination {
    /// Fire primary termination. Best-effort; the caller confirms exit via
    /// the child's own wait channel, not this call's return value.
    pub(crate) fn terminate(&self, pid: u32) {
        match self {
            #[cfg(target_os = "windows")]
            PrimaryTermination::WindowsJob(job) => windows_containment::terminate_job(*job),
            PrimaryTermination::ProcessTree => kill_process_tree(pid),
        }
    }
}

/// Closes the Windows Job handle exactly once, on every code path that drops
/// `PrimaryTermination` — the normal-completion path just as much as the
/// timeout-cleanup path. A manual `close()` call would be easy to forget on
/// one of `spawn_executor`'s several match arms and silently leak the handle
/// again (the exact leak this bounded-cleanup rework exists to fix); `Drop`
/// cannot be skipped.
impl Drop for PrimaryTermination {
    fn drop(&mut self) {
        #[cfg(target_os = "windows")]
        if let PrimaryTermination::WindowsJob(job) = self {
            windows_containment::close_job(*job);
        }
    }
}

/// Spawn `command`, contained before it ever executes: on Windows, suspended
/// and assigned to a kill-on-close Job Object, resumed only after assignment
/// succeeds; on Unix, placed in its own process group. Any containment
/// failure terminates and reaps the child before returning the error.
pub(crate) fn spawn_contained(
    command: &mut Command,
) -> std::io::Result<(std::process::Child, PrimaryTermination)> {
    #[cfg(target_os = "windows")]
    {
        let (child, job) = windows_containment::spawn_contained(command)?;
        Ok((child, PrimaryTermination::WindowsJob(job)))
    }
    #[cfg(unix)]
    {
        let child = unix_containment::spawn_contained(command)?;
        Ok((child, PrimaryTermination::ProcessTree))
    }
    #[cfg(not(any(target_os = "windows", unix)))]
    {
        Ok((command.spawn()?, PrimaryTermination::ProcessTree))
    }
}

/// A contained invocation. Callers authorize executable provenance and argv before construction.
/// Bounded invocations provide a complete environment and immutable executable digest.
pub struct RegressionProcessRequest<'a> {
    program: Option<(&'a Path, &'a str)>,
    environment: Option<&'a [(std::ffi::OsString, std::ffi::OsString)]>,
    deadlines: Option<(Instant, Instant, Instant)>,
    cancellation: Option<&'a std::sync::atomic::AtomicBool>,
    workdir: &'a Path,
    argv: &'a [String],
    stdout: &'a std::fs::File,
    stderr: &'a std::fs::File,
}

impl<'a> RegressionProcessRequest<'a> {
    pub fn new(
        workdir: &'a Path,
        argv: &'a [String],
        stdout: &'a std::fs::File,
        stderr: &'a std::fs::File,
    ) -> Self {
        Self {
            program: None,
            environment: None,
            deadlines: None,
            cancellation: None,
            workdir,
            argv,
            stdout,
            stderr,
        }
    }

    /// Use only a selected Cargo artifact or an executable authorized by trusted configuration.
    /// The digest is checked again before launch. Shell interpretation is never added.
    pub fn with_program(mut self, path: &'a Path, sha256: &'a str) -> Self {
        self.program = Some((path, sha256));
        self
    }

    pub fn with_environment(
        mut self,
        environment: &'a [(std::ffi::OsString, std::ffi::OsString)],
    ) -> Self {
        self.environment = Some(environment);
        self
    }

    /// All setup, execution and cleanup share this monotonic budget, at most 300 seconds.
    pub fn with_deadlines(
        mut self,
        started: Instant,
        stop_at: Instant,
        cleanup_at: Instant,
    ) -> Self {
        self.deadlines = Some((started, stop_at, cleanup_at));
        self
    }

    pub fn with_cancellation(mut self, cancellation: &'a std::sync::atomic::AtomicBool) -> Self {
        self.cancellation = Some(cancellation);
        self
    }
}

#[derive(Debug)]
pub struct RegressionProcessIdentity {
    pid: u32,
    process_birth: Option<String>,
}
impl RegressionProcessIdentity {
    pub fn pid(&self) -> u32 {
        self.pid
    }
    pub fn process_birth(&self) -> Option<&str> {
        self.process_birth.as_deref()
    }
}

#[derive(Debug)]
pub struct RegressionProcessResult {
    process: Option<RegressionProcessIdentity>,
    outcome: RegressionProcessOutcome,
    duration_ms: u64,
}
impl RegressionProcessResult {
    pub fn process(&self) -> Option<&RegressionProcessIdentity> {
        self.process.as_ref()
    }
    pub fn outcome(&self) -> &RegressionProcessOutcome {
        &self.outcome
    }
    pub fn duration_ms(&self) -> u64 {
        self.duration_ms
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegressionTerminationReason {
    StartEvidenceRejected,
    Deadline,
    Cancelled,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegressionFailureStage {
    Spawn,
    StartEvidence,
    Wait,
    Cleanup,
}
#[derive(Debug)]
pub enum RegressionProcessOutcome {
    NotStarted {
        error: String,
    },
    Exited {
        code: Option<i32>,
    },
    Terminated {
        reason: RegressionTerminationReason,
    },
    Unconfirmed {
        stage: RegressionFailureStage,
        error: String,
    },
}
impl RegressionProcessOutcome {
    pub fn is_not_started(&self) -> bool {
        matches!(self, Self::NotStarted { .. })
    }
    pub fn exit_code(&self) -> Option<Option<i32>> {
        if let Self::Exited { code } = self {
            Some(*code)
        } else {
            None
        }
    }
    pub fn termination_reason(&self) -> Option<RegressionTerminationReason> {
        if let Self::Terminated { reason } = self {
            Some(*reason)
        } else {
            None
        }
    }
    pub fn failure_stage(&self) -> Option<RegressionFailureStage> {
        if let Self::Unconfirmed { stage, .. } = self {
            Some(*stage)
        } else {
            None
        }
    }
}

pub(super) fn regression_identity(pid: u32) -> RegressionProcessIdentity {
    RegressionProcessIdentity {
        pid,
        process_birth: process_birth_identity(pid),
    }
}

#[cfg(test)]
thread_local! {
    pub(crate) static REGRESSION_FAULT: std::cell::Cell<u8> = const { std::cell::Cell::new(0) };
    pub(crate) static REGRESSION_REACHED: std::cell::Cell<u8> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(super) fn regression_fault(stage: u8) -> bool {
    REGRESSION_REACHED.with(|reached| reached.set(reached.get() | stage));
    REGRESSION_FAULT.with(|fault| fault.get() & stage != 0)
}

pub(super) fn regression_cleanup(
    child: &mut std::process::Child,
    termination: &PrimaryTermination,
    deadline: Instant,
) -> std::io::Result<()> {
    let pid = child.id();
    termination.terminate(pid);
    #[cfg(test)]
    if regression_fault(8) {
        return Err(std::io::Error::other("injected cleanup uncertainty"));
    }
    let mut reaped = false;
    loop {
        if !reaped {
            reaped = child.try_wait()?.is_some();
        }
        if reaped && regression_containment_empty(termination, pid)? && Instant::now() <= deadline {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "containment cleanup was not confirmed",
            ));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

pub(super) fn regression_containment_empty(
    termination: &PrimaryTermination,
    pid: u32,
) -> std::io::Result<bool> {
    match termination {
        #[cfg(target_os = "windows")]
        PrimaryTermination::WindowsJob(job) => windows_containment::job_empty(*job),
        #[cfg(unix)]
        PrimaryTermination::ProcessTree => {
            let result = unsafe { libc::kill(-(pid as libc::pid_t), 0) };
            if result == 0 {
                Ok(false)
            } else {
                let error = std::io::Error::last_os_error();
                if error.raw_os_error() == Some(libc::ESRCH) {
                    Ok(true)
                } else {
                    Err(error)
                }
            }
        }
        #[cfg(not(unix))]
        PrimaryTermination::ProcessTree => {
            let _ = pid;
            Err(std::io::Error::other("containment cannot be confirmed"))
        }
    }
}

pub(super) fn regression_observe_exit(
    child: &mut std::process::Child,
) -> std::io::Result<Option<std::process::ExitStatus>> {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        // Keep the group leader unreaped until cleanup has signalled its group.
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        let result = unsafe {
            libc::waitid(
                libc::P_PID,
                child.id(),
                &mut info,
                libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
            )
        };
        if result != 0 {
            return Err(std::io::Error::last_os_error());
        }
        if unsafe { info.si_pid() } == 0 {
            return Ok(None);
        }
        let status = unsafe { info.si_status() };
        let raw = if info.si_code == libc::CLD_EXITED {
            status << 8
        } else {
            status
        };
        Ok(Some(std::process::ExitStatus::from_raw(raw)))
    }
    #[cfg(not(unix))]
    {
        child.try_wait()
    }
}

#[cfg(unix)]
pub(super) fn regression_group_custody(pid: u32, birth: Option<&str>) -> std::io::Result<()> {
    let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
    let waited = unsafe {
        libc::waitid(
            libc::P_PID,
            pid,
            &mut info,
            libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
        )
    };
    if waited != 0 {
        return Err(std::io::Error::last_os_error());
    }
    let pgid = unsafe { libc::getpgid(pid as libc::pid_t) };
    if pgid != pid as libc::pid_t {
        #[cfg(target_os = "macos")]
        let exited_leader = pgid == -1
            && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
            && unsafe { info.si_pid() } == pid as libc::pid_t;
        #[cfg(not(target_os = "macos"))]
        let exited_leader = false;
        if !exited_leader {
            return Err(std::io::Error::other("owned process group not retained"));
        }
    }
    #[cfg(target_os = "linux")]
    if birth.is_none() || process_birth_identity(pid).as_deref() != birth {
        return Err(std::io::Error::other("leader birth identity not retained"));
    }
    #[cfg(not(target_os = "linux"))]
    let _ = birth;
    Ok(())
}

pub fn run_contained_regression(
    request: &RegressionProcessRequest<'_>,
    on_started: &mut dyn FnMut(&RegressionProcessIdentity) -> std::io::Result<()>,
) -> RegressionProcessResult {
    let started = request.deadlines.map_or_else(Instant::now, |d| d.0);
    let cleanup_deadline = || {
        request
            .deadlines
            .map_or_else(|| Instant::now() + CLEANUP_GRACE_PERIOD, |d| d.2)
    };
    let stop_reason = || {
        if request
            .cancellation
            .is_some_and(|cancel| cancel.load(Ordering::Acquire))
        {
            Some(RegressionTerminationReason::Cancelled)
        } else if request.deadlines.is_some_and(|d| Instant::now() >= d.1) {
            Some(RegressionTerminationReason::Deadline)
        } else {
            None
        }
    };
    let mut process = None;
    let outcome = (|| {
        #[cfg(not(any(windows, unix)))]
        if request.deadlines.is_some() || request.program.is_some() {
            return RegressionProcessOutcome::NotStarted {
                error: "scope-gap: bounded containment is unavailable".into(),
            };
        }
        if let Some(reason) = stop_reason() {
            return RegressionProcessOutcome::Terminated { reason };
        }
        if let Some((begin, stop, cleanup)) = request.deadlines {
            if begin > Instant::now()
                || stop < begin
                || cleanup < stop
                || cleanup.duration_since(begin) > Duration::from_secs(300)
            {
                return RegressionProcessOutcome::NotStarted {
                    error: "invalid monotonic regression budget".into(),
                };
            }
        }
        if request.deadlines.is_some()
            && (request.program.is_none() || request.environment.is_none())
        {
            return RegressionProcessOutcome::NotStarted {
                error:
                    "bounded regressions require an authorized executable and complete environment"
                        .into(),
            };
        }
        let prepared = (|| -> std::io::Result<Command> {
            let mut command = if let Some((path, expected)) = request.program {
                if request.deadlines.is_none() || request.environment.is_none() {
                    return Err(std::io::Error::other(
                        "explicit programs require deadlines and a complete environment",
                    ));
                }
                if !path.is_absolute() || !path.is_file() || expected.len() != 64 {
                    return Err(std::io::Error::other(
                        "invalid authorized executable identity",
                    ));
                }
                let canonical = std::fs::canonicalize(path)?;
                let path = canonical.as_path();
                let name = path
                    .file_stem()
                    .and_then(|v| v.to_str())
                    .unwrap_or("")
                    .to_ascii_lowercase();
                if matches!(
                    name.as_str(),
                    "cmd" | "powershell" | "pwsh" | "sh" | "bash" | "zsh"
                ) || path
                    .extension()
                    .is_some_and(|v| matches!(v.to_str(), Some("cmd" | "bat" | "ps1")))
                {
                    return Err(std::io::Error::other(
                        "shell programs are not regression entry points",
                    ));
                }
                #[cfg(windows)]
                {
                    if !path
                        .extension()
                        .is_some_and(|v| v.to_string_lossy().eq_ignore_ascii_case("exe"))
                    {
                        return Err(std::io::Error::other(
                            "bounded programs require a native executable",
                        ));
                    }
                }
                let actual = format!("{:x}", Sha256::digest(std::fs::read(path)?));
                if actual != expected {
                    return Err(std::io::Error::other(
                        "authorized executable digest changed",
                    ));
                }
                Command::new(path)
            } else {
                if request.argv.first().map(String::as_str) != Some("test") {
                    return Err(std::io::Error::other(
                        "Cargo arguments must begin with test",
                    ));
                }
                Command::new("cargo")
            };
            if let Some(environment) = request.environment {
                command
                    .env_clear()
                    .envs(environment.iter().map(|(key, value)| (key, value)));
            }
            command
                .args(request.argv)
                .current_dir(request.workdir)
                .stdin(Stdio::null())
                .stdout(Stdio::from(request.stdout.try_clone()?))
                .stderr(Stdio::from(request.stderr.try_clone()?));
            Ok(command)
        })();
        let mut command = match prepared {
            Ok(command) => command,
            Err(error) => {
                return RegressionProcessOutcome::NotStarted {
                    error: error.to_string(),
                }
            }
        };
        if let Some(reason) = stop_reason() {
            return RegressionProcessOutcome::Terminated { reason };
        }
        #[cfg(target_os = "windows")]
        let spawned = windows_containment::spawn_regression(
            &mut command,
            request.deadlines.map(|d| d.1),
            request.deadlines.map(|d| d.2),
            request.cancellation,
        );
        #[cfg(not(target_os = "windows"))]
        let spawned = spawn_contained(&mut command).map_err(|e| {
            (
                None,
                RegressionProcessOutcome::NotStarted {
                    error: e.to_string(),
                },
            )
        });
        let (mut child, termination) = match spawned {
            Ok(pair) => pair,
            Err((identity, outcome)) => {
                process = identity;
                return outcome;
            }
        };
        let identity = regression_identity(child.id());
        process = Some(identity);
        #[cfg(unix)]
        if request.deadlines.is_some() {
            #[cfg(test)]
            let custody_failed = regression_fault(32);
            #[cfg(not(test))]
            let custody_failed = false;
            let custody = regression_group_custody(
                child.id(),
                process.as_ref().and_then(|p| p.process_birth()),
            );
            if custody_failed || custody.is_err() {
                let cleanup = if custody.is_ok() {
                    regression_cleanup(&mut child, &termination, cleanup_deadline())
                } else {
                    Err(std::io::Error::other("group custody unavailable"))
                };
                return RegressionProcessOutcome::Unconfirmed {
                    stage: RegressionFailureStage::Cleanup,
                    error: format!("owned process group not confirmed; cleanup: {cleanup:?}"),
                };
            }
        }
        let finished = std::sync::atomic::AtomicBool::new(false);
        #[cfg(unix)]
        let birth = process
            .as_ref()
            .and_then(|p| p.process_birth())
            .map(str::to_owned);
        #[cfg(unix)]
        let custody_lost = std::sync::atomic::AtomicBool::new(false);
        std::thread::scope(|scope| {
            // The watchdog uses the same containment handle while startup evidence is written.
            // It is joined before reaping or dropping that handle, so it cannot target a reused PID.
            #[cfg(windows)]
            let job = match &termination {
                PrimaryTermination::WindowsJob(job) => *job as usize,
                PrimaryTermination::ProcessTree => 0,
            };
            #[cfg(unix)]
            let pgid = child.id();
            let mut watchdog = if request.deadlines.is_some() {
                let spawned = std::thread::Builder::new()
                    .name("regression-cutoff".into())
                    .spawn_scoped(scope, {
                        let finished = &finished;
                        let stop_reason = &stop_reason;
                        #[cfg(unix)]
                        let birth = &birth;
                        #[cfg(unix)]
                        let custody_lost = &custody_lost;
                        move || {
                            while !finished.load(Ordering::Acquire) {
                                if stop_reason().is_some() {
                                    #[cfg(windows)]
                                    if job != 0 {
                                        windows_containment::terminate_job(
                                            job as windows_containment::JobHandle,
                                        );
                                    }
                                    #[cfg(unix)]
                                    if regression_group_custody(pgid, birth.as_deref()).is_ok() {
                                        kill_process_tree(pgid);
                                    } else {
                                        custody_lost.store(true, Ordering::Release);
                                    }
                                    break;
                                }
                                std::thread::sleep(Duration::from_millis(5));
                            }
                        }
                    });
                match spawned {
                    Ok(handle) => Some(handle),
                    Err(error) => {
                        return match regression_cleanup(
                            &mut child,
                            &termination,
                            cleanup_deadline(),
                        ) {
                            Ok(()) => RegressionProcessOutcome::Unconfirmed {
                                stage: RegressionFailureStage::Spawn,
                                error: format!("cutoff monitor could not start: {error}"),
                            },
                            Err(cleanup) => RegressionProcessOutcome::Unconfirmed {
                                stage: RegressionFailureStage::Cleanup,
                                error: format!("cutoff monitor: {error}; cleanup: {cleanup}"),
                            },
                        };
                    }
                }
            } else {
                None
            };
            let evidence = match process.as_ref() {
                Some(identity) if request.deadlines.is_some() => {
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| on_started(identity)))
                        .unwrap_or_else(|_| {
                            Err(std::io::Error::other("start evidence callback panicked"))
                        })
                }
                Some(identity) => on_started(identity),
                None => Err(std::io::Error::other("missing spawned identity")),
            };
            let mut finish = |child: &mut std::process::Child, outcome| {
                finished.store(true, Ordering::Release);
                if watchdog.take().is_some_and(|handle| handle.join().is_err()) {
                    return RegressionProcessOutcome::Unconfirmed {
                        stage: RegressionFailureStage::Cleanup,
                        error: "containment watchdog failed".into(),
                    };
                }
                #[cfg(unix)]
                if request.deadlines.is_some()
                    && (custody_lost.load(Ordering::Acquire)
                        || regression_group_custody(child.id(), birth.as_deref()).is_err())
                {
                    return RegressionProcessOutcome::Unconfirmed {
                        stage: RegressionFailureStage::Cleanup,
                        error: "owned process group custody lost".into(),
                    };
                }
                match regression_cleanup(child, &termination, cleanup_deadline()) {
                    Ok(()) => outcome,
                    Err(error) => RegressionProcessOutcome::Unconfirmed {
                        stage: RegressionFailureStage::Cleanup,
                        error: error.to_string(),
                    },
                }
            };
            if evidence.is_err() {
                return finish(
                    &mut child,
                    RegressionProcessOutcome::Terminated {
                        reason: RegressionTerminationReason::StartEvidenceRejected,
                    },
                );
            }
            loop {
                if let Some(reason) = stop_reason() {
                    return finish(&mut child, RegressionProcessOutcome::Terminated { reason });
                }
                #[cfg(test)]
                let waited = if regression_fault(4) {
                    Err(std::io::Error::other("injected wait failure"))
                } else {
                    regression_observe_exit(&mut child)
                };
                #[cfg(not(test))]
                let waited = regression_observe_exit(&mut child);
                match waited {
                    Ok(Some(status)) => {
                        let outcome = match stop_reason() {
                            Some(reason) => RegressionProcessOutcome::Terminated { reason },
                            None => RegressionProcessOutcome::Exited {
                                code: status.code(),
                            },
                        };
                        return finish(&mut child, outcome);
                    }
                    Ok(None) => std::thread::sleep(Duration::from_millis(5)),
                    Err(error) => {
                        return finish(
                            &mut child,
                            RegressionProcessOutcome::Unconfirmed {
                                stage: RegressionFailureStage::Wait,
                                error: error.to_string(),
                            },
                        )
                    }
                }
            }
        })
    })();
    RegressionProcessResult {
        process,
        outcome,
        duration_ms: started.elapsed().as_millis().min(u64::MAX as u128) as u64,
    }
}

/// Place each spawned executor in its own dedicated process group before
/// execution, so [`kill_process_tree`] can target the whole group via a
/// negative PGID instead of only the direct child. Deliberate session/process-
/// group breakaway by the executor itself is outside this containment's
/// guarantee — only the group formed at spawn time is covered.
#[cfg(unix)]
pub(super) mod unix_containment {
    use std::os::unix::process::CommandExt;
    use std::process::{Child, Command};

    /// `process_group(0)` (stable std API since Rust 1.64) starts the child in
    /// a brand-new process group whose PGID equals the child's own PID — no
    /// unsafe FFI required, unlike the Windows Job Object path.
    pub(in crate::dispatch) fn spawn_contained(command: &mut Command) -> std::io::Result<Child> {
        command.process_group(0).spawn()
    }
}

#[cfg(target_os = "windows")]
pub(super) mod windows_containment {
    use std::os::windows::io::AsRawHandle;
    use std::os::windows::process::CommandExt;
    use std::process::{Child, Command};
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Thread32First, Thread32Next, TH32CS_SNAPTHREAD, THREADENTRY32,
    };
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
        SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };
    use windows_sys::Win32::System::Threading::{
        OpenThread, ResumeThread, CREATE_SUSPENDED, THREAD_SUSPEND_RESUME,
    };

    /// Raw Job Object handle, threaded back to the caller so timeout cleanup
    /// can invoke [`terminate_job`] as primary termination and [`close_job`]
    /// once cleanup is fully resolved — never closed early, since
    /// `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` would race-kill the child the
    /// moment the last handle closes.
    pub(in crate::dispatch) type JobHandle = HANDLE;

    /// Spawn `command` suspended (`CREATE_SUSPENDED`), assign it to a
    /// kill-on-close Job Object, then resume its initial thread only after
    /// assignment succeeds. Any failure (Job creation, spawn, assignment,
    /// initial-thread lookup, resume) terminates and reaps the child —
    /// containment fails closed, never leaving a runnable unconfirmed child.
    /// Returns the Job handle alongside the child; the caller owns its
    /// lifetime (see [`terminate_job`], [`close_job`]).
    pub(in crate::dispatch) fn spawn_contained(
        command: &mut Command,
    ) -> std::io::Result<(Child, JobHandle)> {
        let job = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if job.is_null() {
            return Err(std::io::Error::last_os_error());
        }
        if let Err(e) = set_kill_on_close(job) {
            unsafe { CloseHandle(job) };
            return Err(e);
        }

        let mut child = match command.creation_flags(CREATE_SUSPENDED).spawn() {
            Ok(c) => c,
            Err(e) => {
                unsafe { CloseHandle(job) };
                return Err(e);
            }
        };

        let process_handle = child.as_raw_handle() as HANDLE;
        if unsafe { AssignProcessToJobObject(job, process_handle) } == 0 {
            let e = std::io::Error::last_os_error();
            terminate_and_reap(&mut child);
            unsafe { CloseHandle(job) };
            return Err(e);
        }

        if let Err(e) = resume_initial_thread(child.id()) {
            terminate_and_reap(&mut child);
            unsafe { CloseHandle(job) };
            return Err(e);
        }

        Ok((child, job))
    }

    pub(in crate::dispatch) fn spawn_regression(
        command: &mut Command,
        stop_at: Option<std::time::Instant>,
        cleanup_at: Option<std::time::Instant>,
        cancellation: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<
        (Child, super::PrimaryTermination),
        (
            Option<super::RegressionProcessIdentity>,
            super::RegressionProcessOutcome,
        ),
    > {
        use super::{RegressionFailureStage, RegressionProcessOutcome};
        let before_child = |e: std::io::Error| {
            (
                None,
                RegressionProcessOutcome::NotStarted {
                    error: e.to_string(),
                },
            )
        };
        let job = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if job.is_null() {
            return Err(before_child(std::io::Error::last_os_error()));
        }
        if let Err(e) = set_kill_on_close(job) {
            unsafe { CloseHandle(job) };
            return Err(before_child(e));
        }
        let mut child = match command.creation_flags(CREATE_SUSPENDED).spawn() {
            Ok(child) => child,
            Err(e) => {
                unsafe { CloseHandle(job) };
                return Err(before_child(e));
            }
        };
        let identity = super::regression_identity(child.id());
        #[cfg(test)]
        let assign_fault = super::regression_fault(1);
        #[cfg(not(test))]
        let assign_fault = false;
        let assigned = !assign_fault
            && unsafe { AssignProcessToJobObject(job, child.as_raw_handle() as HANDLE) } != 0;
        let mut stopped = None;
        let failure = if assigned {
            #[cfg(test)]
            let resume_fault = super::regression_fault(2);
            #[cfg(not(test))]
            let resume_fault = false;
            if resume_fault {
                Some(std::io::Error::other("injected resume failure"))
            } else {
                resume_initial_thread_checked(child.id(), &mut || {
                    #[cfg(test)]
                    let forced_cancel = super::regression_fault(16);
                    #[cfg(not(test))]
                    let forced_cancel = false;
                    stopped = if forced_cancel
                        || cancellation
                            .is_some_and(|cancel| cancel.load(std::sync::atomic::Ordering::Acquire))
                    {
                        Some(super::RegressionTerminationReason::Cancelled)
                    } else if stop_at.is_some_and(|deadline| std::time::Instant::now() >= deadline)
                    {
                        Some(super::RegressionTerminationReason::Deadline)
                    } else {
                        None
                    };
                    match stopped {
                        Some(reason) => Err(std::io::Error::other(format!(
                            "regression stopped before resume: {reason:?}"
                        ))),
                        None => Ok(()),
                    }
                })
                .err()
            }
        } else {
            Some(if assign_fault {
                std::io::Error::other("injected assignment failure")
            } else {
                std::io::Error::last_os_error()
            })
        };
        if let Some(error) = failure {
            let _ = child.kill();
            let termination = super::PrimaryTermination::WindowsJob(job);
            let cleanup = if assigned {
                super::regression_cleanup(
                    &mut child,
                    &termination,
                    cleanup_at
                        .unwrap_or_else(|| std::time::Instant::now() + super::CLEANUP_GRACE_PERIOD),
                )
            } else {
                let deadline = cleanup_at
                    .unwrap_or_else(|| std::time::Instant::now() + super::CLEANUP_GRACE_PERIOD);
                loop {
                    match child.try_wait() {
                        Ok(Some(_)) => {
                            break job_empty(job).and_then(|empty| {
                                if empty && std::time::Instant::now() <= deadline {
                                    Ok(())
                                } else {
                                    Err(std::io::Error::other(
                                        "job cleanup was not confirmed within deadline",
                                    ))
                                }
                            })
                        }
                        Err(e) => break Err(e),
                        Ok(None) if std::time::Instant::now() >= deadline => {
                            break Err(std::io::Error::new(
                                std::io::ErrorKind::TimedOut,
                                "child cleanup was not confirmed",
                            ))
                        }
                        Ok(None) => std::thread::sleep(std::time::Duration::from_millis(10)),
                    }
                }
            };
            let outcome = match cleanup {
                Ok(()) if stopped.is_some() => RegressionProcessOutcome::Terminated {
                    reason: stopped.unwrap_or(super::RegressionTerminationReason::Deadline),
                },
                Ok(()) => RegressionProcessOutcome::NotStarted {
                    error: error.to_string(),
                },
                Err(cleanup) => RegressionProcessOutcome::Unconfirmed {
                    stage: RegressionFailureStage::Cleanup,
                    error: format!("spawn: {error}; cleanup: {cleanup}"),
                },
            };
            return Err((Some(identity), outcome));
        }
        Ok((child, super::PrimaryTermination::WindowsJob(job)))
    }

    pub(in crate::dispatch) fn job_empty(job: JobHandle) -> std::io::Result<bool> {
        use windows_sys::Win32::System::JobObjects::{
            JobObjectBasicAccountingInformation, QueryInformationJobObject,
            JOBOBJECT_BASIC_ACCOUNTING_INFORMATION,
        };
        let mut info: JOBOBJECT_BASIC_ACCOUNTING_INFORMATION = unsafe { std::mem::zeroed() };
        let ok = unsafe {
            QueryInformationJobObject(
                job,
                JobObjectBasicAccountingInformation,
                &mut info as *mut _ as *mut _,
                std::mem::size_of_val(&info) as u32,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            Err(std::io::Error::last_os_error())
        } else {
            Ok(info.ActiveProcesses == 0)
        }
    }

    /// Primary timeout termination: kill every process in the Job immediately
    /// (does not require closing the handle, unlike relying on kill-on-close).
    /// Best-effort — the caller confirms exit via the child's own wait channel.
    pub(in crate::dispatch) fn terminate_job(job: JobHandle) {
        use windows_sys::Win32::System::JobObjects::TerminateJobObject;
        unsafe {
            TerminateJobObject(job, 1);
        }
    }

    /// Close the Job handle once cleanup (confirmed or unconfirmed) is fully
    /// resolved. Safe to call exactly once, after the caller is done with it.
    pub(in crate::dispatch) fn close_job(job: JobHandle) {
        unsafe { CloseHandle(job) };
    }

    fn set_kill_on_close(job: HANDLE) -> std::io::Result<()> {
        let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let ok = unsafe {
            SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                &info as *const _ as *const _,
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        };
        if ok == 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }

    /// Terminate and reap `child`, best-effort — used only on a containment
    /// failure path where the child must not be left running or zombied.
    fn terminate_and_reap(child: &mut Child) {
        let _ = child.kill();
        let _ = child.wait();
    }

    /// Locate `pid`'s initial (first-created) thread via a ToolHelp snapshot
    /// and resume it. A suspended-launched process has exactly one thread
    /// until it resumes, so the first (and only) `TH32CS_SNAPTHREAD` entry
    /// owned by `pid` is always the right one.
    fn resume_initial_thread(pid: u32) -> std::io::Result<()> {
        resume_initial_thread_checked(pid, &mut || Ok(()))
    }

    fn resume_initial_thread_checked(
        pid: u32,
        before_resume: &mut dyn FnMut() -> std::io::Result<()>,
    ) -> std::io::Result<()> {
        let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
        if snapshot == INVALID_HANDLE_VALUE {
            return Err(std::io::Error::last_os_error());
        }

        let mut entry: THREADENTRY32 = unsafe { std::mem::zeroed() };
        entry.dwSize = std::mem::size_of::<THREADENTRY32>() as u32;
        let mut found_tid = None;
        let mut has_entry = unsafe { Thread32First(snapshot, &mut entry) } != 0;
        while has_entry {
            if entry.th32OwnerProcessID == pid {
                found_tid = Some(entry.th32ThreadID);
                break;
            }
            has_entry = unsafe { Thread32Next(snapshot, &mut entry) } != 0;
        }
        unsafe { CloseHandle(snapshot) };

        let tid = found_tid.ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!("no initial thread found for pid {pid}"),
            )
        })?;

        let thread_handle = unsafe { OpenThread(THREAD_SUSPEND_RESUME, 0, tid) };
        if thread_handle.is_null() {
            return Err(std::io::Error::last_os_error());
        }
        if let Err(error) = before_resume() {
            unsafe { CloseHandle(thread_handle) };
            return Err(error);
        }
        let resumed = unsafe { ResumeThread(thread_handle) };
        unsafe { CloseHandle(thread_handle) };
        if resumed == u32::MAX {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }
}

/// Kill a process tree rooted at `pid`.
pub(super) fn kill_process_tree(pid: u32) {
    #[cfg(target_os = "windows")]
    {
        let _ = Command::new("taskkill")
            .args(["/F", "/T", "/PID", &pid.to_string()])
            .output();
    }
    #[cfg(unix)]
    {
        // `spawn_contained` placed this child in its own process group with
        // PGID == its PID (`process_group(0)`), so the negative PID targets
        // the whole group — every process the executor spawned, not just the
        // direct child. Deliberate group/session breakaway by the executor is
        // outside this guarantee (see `unix_containment`).
        let pgid = pid as libc::pid_t;
        unsafe {
            libc::kill(-pgid, libc::SIGKILL);
        }
    }
    #[cfg(not(any(target_os = "windows", unix)))]
    {
        let _ = Command::new("kill").args(["-9", &pid.to_string()]).output();
    }
}
