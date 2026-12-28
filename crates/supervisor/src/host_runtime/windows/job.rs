//! The Job Object that owns one launch's processes. It bounds how many
//! there are, how much memory they take and, when asked, how much processor
//! time they get, applies every user-interface restriction, suppresses
//! error dialogs and kills every member when its last handle closes.
//! Breakaway is never allowed. A job controls lifetime and resources; it is
//! not the access boundary.
//!
//! Windows enforces the bounds itself: a process past the count is ended
//! as it joins, a commit past a memory bound fails, and a capped job's
//! threads wait for the next scheduling interval. So that a launch which
//! ran into a bound can be stopped and reported, each job also has a
//! completion port, where Windows posts a message when the process count
//! or a memory bound was hit ([`Job::exceeded`]). Windows does not
//! guarantee the delivery of these messages; the bounds hold either way.
//! The processor cap is a rate, so there is nothing to exceed and no
//! message for it.
use super::sys::{Handle, check};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::ffi::c_void;
use std::os::windows::io::AsRawHandle;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::IO::{CreateIoCompletionPort, GetQueuedCompletionStatus};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, IsProcessInJob, JOB_OBJECT_CPU_RATE_CONTROL_ENABLE,
    JOB_OBJECT_CPU_RATE_CONTROL_HARD_CAP, JOB_OBJECT_LIMIT_ACTIVE_PROCESS,
    JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION, JOB_OBJECT_LIMIT_JOB_MEMORY,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOB_OBJECT_LIMIT_PROCESS_MEMORY,
    JOBOBJECT_ASSOCIATE_COMPLETION_PORT, JOBOBJECT_BASIC_ACCOUNTING_INFORMATION,
    JOBOBJECT_BASIC_UI_RESTRICTIONS, JOBOBJECT_CPU_RATE_CONTROL_INFORMATION,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectAssociateCompletionPortInformation,
    JobObjectBasicAccountingInformation, JobObjectBasicUIRestrictions,
    JobObjectCpuRateControlInformation, JobObjectExtendedLimitInformation,
    QueryInformationJobObject, SetInformationJobObject, TerminateJobObject,
};
use windows_sys::Win32::System::SystemServices::{
    JOB_OBJECT_MSG_ACTIVE_PROCESS_LIMIT, JOB_OBJECT_MSG_JOB_MEMORY_LIMIT,
    JOB_OBJECT_MSG_PROCESS_MEMORY_LIMIT, JOB_OBJECT_UILIMIT_ALL,
};

/// How often an emptying job is looked at.
const POLL: Duration = Duration::from_millis(20);
/// How long a program that could not be put into a job may take to be gone.
const ENDING: Duration = Duration::from_secs(1);
/// The exit code of a process the launcher killed.
const KILLED: u32 = 1;

/// The bounds of one launch's job.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Limits {
    /// The most processes alive in the job at once.
    pub processes: u32,
    /// The most memory one process may commit, in MiB.
    pub process_memory_mb: usize,
    /// The most memory the whole job may commit, in MiB.
    pub job_memory_mb: usize,
    /// The most processor time the job's threads get, as a percentage of
    /// all the host's processors together, held as a hard cap; 0 sets no
    /// cap. An older request without the entry asks for none.
    #[serde(default)]
    pub cpu_percent: u32,
    /// Whether the launcher kills the launch once its job reports that the
    /// process count or a memory bound was hit ([`Job::exceeded`]). Off
    /// for an older request and for the probes, whose launches run into
    /// their bounds on purpose and report what Windows did.
    #[serde(default)]
    pub stop_when_exceeded: bool,
}

/// The most MiB a memory bound can name: its byte count must fit a `usize`.
const MOST_MB: usize = usize::MAX >> 20;

impl Limits {
    /// Refuses bounds Windows could not hold: no process at all, no memory,
    /// a byte count that overflows, or more than all of the processors.
    pub fn validate(&self) -> Result<()> {
        ensure!(self.processes >= 1, "a launch needs at least 1 process");
        for (name, mb) in [
            ("process_memory_mb", self.process_memory_mb),
            ("job_memory_mb", self.job_memory_mb),
        ] {
            ensure!((1..=MOST_MB).contains(&mb), "{name} must be 1 to {MOST_MB}");
        }
        ensure!(
            self.cpu_percent <= 100,
            "cpu_percent must be 0 (no cap) to 100"
        );
        Ok(())
    }
}

/// A bound of its job that a launch ran into.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Exceeded {
    /// A process joined past [`Limits::processes`]; Windows ended it.
    Processes,
    /// A process tried to commit past [`Limits::process_memory_mb`].
    ProcessMemory,
    /// The job tried to commit past [`Limits::job_memory_mb`].
    JobMemory,
}

impl Exceeded {
    /// The word a ledger and an `observe` answer carry.
    pub fn name(self) -> &'static str {
        match self {
            Self::Processes => "processes",
            Self::ProcessMemory => "process_memory",
            Self::JobMemory => "job_memory",
        }
    }

    /// The bound a job message names, when it names one.
    fn of_message(message: u32) -> Option<Self> {
        match message {
            JOB_OBJECT_MSG_ACTIVE_PROCESS_LIMIT => Some(Self::Processes),
            JOB_OBJECT_MSG_PROCESS_MEMORY_LIMIT => Some(Self::ProcessMemory),
            JOB_OBJECT_MSG_JOB_MEMORY_LIMIT => Some(Self::JobMemory),
            _ => None,
        }
    }
}

/// One launch's unnamed Job Object and the completion port its messages
/// arrive at. The job is declared first, so it closes first.
#[derive(Debug)]
pub struct Job {
    job: Handle,
    port: Handle,
}

impl Job {
    /// Creates an unnamed job with `limits` and every restriction applied,
    /// reporting to a completion port of its own.
    pub fn create(limits: Limits) -> Result<Self> {
        limits.validate()?;
        let job = Self::unnamed()?;
        job.report_to_port()?;
        job.bound(limits)?;
        job.cap_processor(limits.cpu_percent)?;
        job.restrict_interface()?;
        Ok(job)
    }

    /// Creates an unnamed job that only holds the host's own helpers
    /// together: it ends them all when it is terminated or closed, and
    /// bounds nothing.
    pub fn holding() -> Result<Self> {
        let job = Self::unnamed()?;
        // SAFETY: the structure is plain data; all-zero is a valid value.
        let mut information: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
        information.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let class = JobObjectExtendedLimitInformation;
        job.set(class, &information, "job limits")?;
        Ok(job)
    }

    /// Puts `process`, and whatever it starts from then on, into the job.
    pub fn take(&self, process: &std::process::Child) -> Result<()> {
        // SAFETY: both handles are live.
        let taken = unsafe { AssignProcessToJobObject(self.job.raw(), process.as_raw_handle()) };
        check(taken, "AssignProcessToJobObject")
    }

    /// As [`Job::take`], for a program that may already have ended: Windows
    /// puts no such process into a job, and there is nothing left to hold.
    /// One that is just ending is given a moment to be gone.
    pub fn take_live(&self, process: &mut std::process::Child) -> Result<()> {
        let Err(refused) = self.take(process) else {
            return Ok(());
        };
        let asked = Instant::now();
        while process.try_wait()?.is_none() {
            if asked.elapsed() >= ENDING {
                return Err(refused);
            }
            std::thread::sleep(POLL);
        }
        Ok(())
    }

    /// An unnamed job without a limit, and a completion port for it.
    fn unnamed() -> Result<Self> {
        // SAFETY: no attributes and no name: an unnamed job only this
        // process holds a handle to.
        let raw = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        let job = Handle::owned(raw, "CreateJobObjectW")?;
        // SAFETY: no file and no existing port: a new port only this
        // process holds a handle to.
        let raw =
            unsafe { CreateIoCompletionPort(INVALID_HANDLE_VALUE, std::ptr::null_mut(), 0, 1) };
        let port = Handle::owned(raw, "CreateIoCompletionPort")?;
        Ok(Self { job, port })
    }

    /// Has Windows post the job's messages to its port. Done while the job
    /// is empty, so no message of a process is missed.
    fn report_to_port(&self) -> Result<()> {
        let association = JOBOBJECT_ASSOCIATE_COMPLETION_PORT {
            CompletionKey: std::ptr::null_mut(),
            CompletionPort: self.port.raw(),
        };
        let class = JobObjectAssociateCompletionPortInformation;
        self.set(class, &association, "job completion port")
    }

    /// Holds the job's threads to `percent` of all processors as a hard
    /// cap; 0 leaves the job uncapped.
    fn cap_processor(&self, percent: u32) -> Result<()> {
        if percent == 0 {
            return Ok(());
        }
        // SAFETY: the structure is plain data; all-zero is a valid value.
        let mut rate: JOBOBJECT_CPU_RATE_CONTROL_INFORMATION = unsafe { std::mem::zeroed() };
        rate.ControlFlags =
            JOB_OBJECT_CPU_RATE_CONTROL_ENABLE | JOB_OBJECT_CPU_RATE_CONTROL_HARD_CAP;
        // Windows counts the rate in cycles per 10,000: a percentage times 100.
        rate.Anonymous.CpuRate = percent * 100;
        self.set(JobObjectCpuRateControlInformation, &rate, "job CPU rate")
    }

    /// Every bound the job's messages say was hit since the last call, in
    /// a fixed order and each once. It never waits.
    pub fn exceeded(&self) -> Vec<Exceeded> {
        let mut seen = std::collections::BTreeSet::new();
        while let Some(message) = self.message() {
            seen.extend(Exceeded::of_message(message));
        }
        seen.into_iter().collect()
    }

    /// The next message waiting at the port, if one is.
    fn message(&self) -> Option<u32> {
        let (mut message, mut key) = (0_u32, 0_usize);
        let mut detail = std::ptr::null_mut();
        // SAFETY: the three outputs are writable; a zero wait returns at
        // once whether or not a message is there.
        let taken = unsafe {
            GetQueuedCompletionStatus(self.port.raw(), &mut message, &mut key, &mut detail, 0)
        };
        (taken != 0).then_some(message)
    }

    /// The processor time the job's processes have used so far, in
    /// milliseconds; `None` when Windows would not say.
    pub fn cpu_ms(&self) -> Option<u64> {
        let accounting = self.accounting()?;
        let ticks = accounting.TotalUserTime + accounting.TotalKernelTime;
        u64::try_from(ticks / 10_000).ok()
    }

    /// Applies the process, memory, dialog and kill-on-close limits.
    fn bound(&self, limits: Limits) -> Result<()> {
        // SAFETY: the structure is plain data; all-zero is a valid value.
        let mut information: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
        information.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_ACTIVE_PROCESS
            | JOB_OBJECT_LIMIT_PROCESS_MEMORY
            | JOB_OBJECT_LIMIT_JOB_MEMORY
            | JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION
            | JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        information.BasicLimitInformation.ActiveProcessLimit = limits.processes;
        information.ProcessMemoryLimit = limits.process_memory_mb << 20;
        information.JobMemoryLimit = limits.job_memory_mb << 20;
        self.set(
            JobObjectExtendedLimitInformation,
            &information,
            "job limits",
        )
    }

    /// Applies every user-interface restriction a job offers.
    fn restrict_interface(&self) -> Result<()> {
        let restrictions = JOBOBJECT_BASIC_UI_RESTRICTIONS {
            UIRestrictionsClass: JOB_OBJECT_UILIMIT_ALL,
        };
        let class = JobObjectBasicUIRestrictions;
        self.set(class, &restrictions, "job user-interface restrictions")
    }

    /// Sets one information class of the job from `value`.
    fn set<T>(&self, class: i32, value: &T, operation: &str) -> Result<()> {
        let (pointer, size) = (std::ptr::from_ref(value).cast::<c_void>(), size_of::<T>());
        // SAFETY: `pointer` is readable for `size` bytes of the structure
        // this information class takes.
        let set = unsafe { SetInformationJobObject(self.job.raw(), class, pointer, size as u32) };
        check(set, operation)
    }

    /// The job handle, for process creation; it stays owned here.
    pub fn handle(&self) -> HANDLE {
        self.job.raw()
    }

    /// Whether `process` is a member of this job, as Windows reports it.
    pub(crate) fn contains(&self, process: HANDLE) -> Result<bool> {
        let mut inside = 0;
        // SAFETY: both handles are live and `inside` receives the answer.
        let asked = unsafe { IsProcessInJob(process, self.job.raw(), &mut inside) };
        check(asked, "IsProcessInJob")?;
        Ok(inside != 0)
    }

    /// How many processes the job holds now; `None` when Windows would not
    /// say.
    pub fn active(&self) -> Option<u32> {
        Some(self.accounting()?.ActiveProcesses)
    }

    /// The job's accounting as Windows keeps it; `None` when Windows would
    /// not say.
    fn accounting(&self) -> Option<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION> {
        // SAFETY: the structure is plain data; all-zero is a valid value.
        let mut accounting: JOBOBJECT_BASIC_ACCOUNTING_INFORMATION = unsafe { std::mem::zeroed() };
        let pointer = std::ptr::from_mut(&mut accounting).cast::<c_void>();
        let size = size_of::<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION>() as u32;
        let class = JobObjectBasicAccountingInformation;
        // SAFETY: `pointer` is writable for `size` bytes; the length output
        // is optional.
        let read = unsafe {
            QueryInformationJobObject(self.job.raw(), class, pointer, size, std::ptr::null_mut())
        };
        (read != 0).then_some(accounting)
    }

    /// Kills every process in the job without waiting for it to empty.
    pub fn kill(&self) {
        // SAFETY: the job handle is live; the exit code is a plain integer.
        unsafe { TerminateJobObject(self.job.raw(), KILLED) };
    }

    /// Kills every process in the job and waits up to `patience` for it to
    /// empty; true when Windows reports no process left.
    pub fn terminate(&self, patience: Duration) -> bool {
        self.kill();
        self.empties(patience)
    }

    /// Waits up to `patience` for the job to empty by itself, killing
    /// nothing; true when Windows reports no process left.
    pub fn empties(&self, patience: Duration) -> bool {
        let deadline = Instant::now() + patience;
        loop {
            if self.active() == Some(0) {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(POLL);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    #[test]
    fn a_new_job_is_empty_and_does_not_hold_this_process() {
        let limits = Limits {
            processes: 4,
            process_memory_mb: 64,
            job_memory_mb: 128,
            cpu_percent: 25,
            stop_when_exceeded: false,
        };
        let job = Job::create(limits).unwrap();
        assert_eq!(job.active(), Some(0));
        assert_eq!(job.exceeded(), []);
        assert_eq!(job.cpu_ms(), Some(0));
        // SAFETY: GetCurrentProcess returns a pseudo-handle that needs no close.
        assert!(!job.contains(unsafe { GetCurrentProcess() }).unwrap());
        assert!(job.terminate(Duration::from_secs(1)));
    }

    #[test]
    fn a_program_that_has_already_ended_needs_no_job() {
        let job = Job::holding().unwrap();
        let mut command = std::process::Command::new("cmd");
        let mut child = command.args(["/c", "exit 3"]).spawn().unwrap();
        std::thread::sleep(Duration::from_secs(1));
        assert!(job.take(&child).is_err(), "Windows takes it after all");
        job.take_live(&mut child).unwrap();
        assert_eq!(child.wait().unwrap().code(), Some(3));
    }

    #[test]
    fn bounds_windows_could_not_hold_are_refused_before_a_job_is_made() {
        let sound = Limits {
            processes: 1,
            process_memory_mb: 1,
            job_memory_mb: 1,
            cpu_percent: 0,
            stop_when_exceeded: false,
        };
        sound.validate().unwrap();
        let broken: [fn(&mut Limits); 5] = [
            |l| l.processes = 0,
            |l| l.process_memory_mb = 0,
            |l| l.job_memory_mb = MOST_MB + 1,
            |l| l.cpu_percent = 101,
            |l| l.process_memory_mb = usize::MAX,
        ];
        for (index, change) in broken.iter().enumerate() {
            let mut limits = sound;
            change(&mut limits);
            assert!(limits.validate().is_err(), "case {index}");
            assert!(Job::create(limits).is_err(), "case {index}");
        }
    }

    #[test]
    fn a_request_without_a_processor_cap_asks_for_none() {
        let text = r#"{"processes": 4, "process_memory_mb": 64, "job_memory_mb": 128}"#;
        let limits: Limits = serde_json::from_str(text).unwrap();
        assert_eq!(limits.cpu_percent, 0);
        assert!(!limits.stop_when_exceeded, "nor to be stopped at a bound");
    }
}
