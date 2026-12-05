//! Opt-in CSEP v1 client for a hash-pinned candidate package.

pub(super) mod capture;
mod wire;

use super::{
    SimError, TrustedModelPackage,
    process::{POLL, REAP_TIMEOUT, Worker, terminate_child},
};
use std::{
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, SyncSender},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use wire::{ChannelStream, ChannelUpdate, Frame, ModelStream, ModelUpdate, Stream, Update};

const MAX_JOB_TIMEOUT: Duration = Duration::from_secs(10);
const CANCEL_GRACE: Duration = Duration::from_millis(100);

#[derive(Clone, Copy, Debug)]
pub enum Analysis {
    OperatingPoint,
    Transient { step: f64, stop: f64 },
    DcSweep { start: f64, stop: f64, step: f64 },
    LinearAc { start: f64, stop: f64, points: u32 },
}

#[derive(Clone, Copy, Debug)]
pub struct AnalogJob<'a> {
    pub run_id: u64,
    pub generation: u64,
    pub deck: &'a str,
    pub node: &'a str,
    pub sample_limit: u32,
    pub analysis: Analysis,
}

#[derive(Clone, Copy, Debug)]
#[repr(u8)]
pub enum ObservationKind {
    Voltage = 1,
    BranchCurrent = 2,
}

#[derive(Clone, Copy, Debug)]
pub struct Observation<'a> {
    pub kind: ObservationKind,
    pub name: &'a str,
}

#[derive(Clone, Copy, Debug)]
pub struct ChannelJob<'a> {
    pub run_id: u64,
    pub generation: u64,
    pub deck: &'a str,
    pub channels: &'a [Observation<'a>],
    /// Independent voltage/current source for DC sweep. Other analyses omit it.
    pub source: Option<&'a str>,
    pub sample_limit: u32,
    pub analysis: Analysis,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ChannelRow {
    /// Zero for OP, seconds for transient, source units for DC and Hz for AC.
    pub axis: f64,
    /// Real and imaginary values in descriptor order, in volts or amperes.
    pub values: Vec<(f64, f64)>,
}

#[derive(Clone, Copy, Debug)]
pub struct Placement<'a> {
    pub model: u8,
    pub nodes: &'a [u16],
}

#[derive(Clone, Copy, Debug)]
pub struct ModelJob<'a> {
    pub run_id: u64,
    pub generation: u64,
    pub deck: &'a str,
    pub sample_limit: u32,
    pub event_limit: u32,
    pub analysis: Analysis,
    pub channels: &'a [Observation<'a>],
    pub event_names: &'a [&'a str],
    pub placements: &'a [Placement<'a>],
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ModelEvent {
    pub seconds: f64,
    pub channel: u8,
    pub state: u8,
    pub strength: u8,
}

#[derive(Debug, PartialEq)]
pub struct ModelRow {
    pub seconds: f64,
    pub values: Vec<(f64, f64)>,
}

pub struct ModelProfile {
    pub root: PathBuf,
    pub catalog_sha256: String,
    pub bindings_sha256: String,
    pub module: PathBuf,
    pub module_sha256: String,
    pub numerical: Option<PathBuf>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sample {
    pub seconds: f64,
    pub volts: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NativeStatus {
    Invalid,
    Unsupported,
    ResourceLimit,
    Cancelled,
    Failure,
    State,
    Abi,
    Containment,
    Protocol,
    Timeout,
    Singular,
    NonConvergent,
}

#[derive(Debug, PartialEq, Eq)]
pub enum CsepError {
    Hardware(SimError),
    Native {
        status: NativeStatus,
        diagnostic: String,
    },
}

impl From<SimError> for CsepError {
    fn from(error: SimError) -> Self {
        Self::Hardware(error)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct Completion {
    pub sample_count: u32,
}

#[derive(Debug, PartialEq, Eq)]
pub struct ModelCompletion {
    pub sample_count: u32,
    pub event_count: u32,
}

pub struct CsepWorker {
    worker: Worker,
    native: Worker,
    models: Option<ModelProfile>,
    quarantined: AtomicBool,
    admission: Mutex<()>,
}

impl CsepWorker {
    pub fn new(
        worker: PathBuf,
        worker_sha256: &str,
        native: PathBuf,
        native_sha256: &str,
    ) -> Result<Self, SimError> {
        let worker = Worker::new_pinned(worker, worker_sha256)?;
        let native = Worker::new_pinned(native, native_sha256)?;
        let package = worker
            .executable()
            .parent()
            .ok_or(SimError::BackendUnavailable)?;
        let native_name = if cfg!(windows) {
            "ngspice.dll"
        } else {
            "libngspice.so.0"
        };
        if native.executable().parent() != Some(package)
            || package.join(native_name).canonicalize().as_deref().ok() != Some(native.executable())
        {
            return Err(SimError::BackendIdentityMismatch);
        }
        Ok(Self {
            worker,
            native,
            models: None,
            quarantined: AtomicBool::new(false),
            admission: Mutex::new(()),
        })
    }

    pub fn with_models(mut self, mut config: ModelProfile) -> Result<Self, SimError> {
        if !config.root.is_absolute()
            || config
                .numerical
                .as_ref()
                .is_some_and(|path| !path.is_absolute())
        {
            return Err(SimError::BackendUnavailable);
        }
        load_model_package(&config)?;
        Worker::new_pinned(config.module.clone(), &config.module_sha256)?;
        config.module_sha256.make_ascii_lowercase();
        self.models = Some(config);
        Ok(self)
    }

    pub(super) fn model_package(&self) -> Result<TrustedModelPackage, SimError> {
        load_model_package(self.models.as_ref().ok_or(SimError::BackendUnavailable)?)
    }

    pub(super) fn ensure_available(&self) -> Result<(), SimError> {
        if self.quarantined.load(Ordering::Acquire) {
            return Err(SimError::SafeStateFailed);
        }
        Ok(())
    }

    fn confirm_cleanup<T>(&self, result: Result<T, SimError>) -> Result<T, SimError> {
        if matches!(result, Err(SimError::SafeStateFailed)) {
            self.quarantine();
        }
        result
    }

    fn quarantine(&self) {
        let _admission = self
            .admission
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        self.quarantined.store(true, Ordering::Release);
    }

    fn start(
        &self,
        profile: Option<&ModelProfile>,
        deadline: Instant,
        stop: &AtomicBool,
    ) -> Result<Connection, SimError> {
        let _admission = self
            .admission
            .lock()
            .map_err(|_| SimError::SafeStateFailed)?;
        self.ensure_available()?;
        check_live(deadline, stop)?;
        let connection = Connection::start(&self.worker, &self.native, profile, deadline, stop);
        if matches!(connection, Err(SimError::SafeStateFailed)) {
            self.quarantined.store(true, Ordering::Release);
        }
        connection
    }

    pub(super) fn check_model_profile(&self, timeout: Duration) -> Result<(), SimError> {
        self.ensure_available()?;
        let profile = self.models.as_ref().ok_or(SimError::BackendUnavailable)?;
        let stop = AtomicBool::new(false);
        let deadline = Instant::now() + timeout;
        let mut connection = self.start(Some(profile), deadline, &stop)?;
        let result = (|| {
            connection.send(Frame::hello_for(wire::DIGITAL))?;
            connection
                .next_frame(deadline, &stop)?
                .ack_for(wire::DIGITAL)
        })();
        self.confirm_cleanup(connection.close())?;
        result
    }

    /// Sample callbacks are provisional and must return promptly. Commit a
    /// complete capture only after this method returns a successful completion.
    pub fn run_analog(
        &self,
        job: AnalogJob<'_>,
        timeout: Duration,
        stop: &AtomicBool,
        mut on_chunk: impl FnMut(&[Sample]) -> Result<(), SimError>,
    ) -> Result<Completion, CsepError> {
        self.run(
            Frame::job(&job)?,
            wire::ANALOG,
            None,
            timeout,
            stop,
            |connection, deadline, stop| {
                let mut stream = Stream::new(&job);
                let (count, failure) = loop {
                    match stream.receive(connection.next_frame(deadline, stop)?)? {
                        Update::Chunk(samples) => on_chunk(&samples)?,
                        Update::Terminal(count, failure) => break (count, failure),
                    }
                };
                connection.input.take();
                connection.finish(deadline, stop)?;
                if let Some((status, diagnostic)) = failure {
                    return Err(CsepError::Native { status, diagnostic });
                }
                Ok(Completion {
                    sample_count: count,
                })
            },
        )
    }

    /// Channels and their native axes are provisional until terminal validation and reap.
    pub fn run_channels(
        &self,
        job: ChannelJob<'_>,
        timeout: Duration,
        stop: &AtomicBool,
        mut on_rows: impl FnMut(&[ChannelRow]) -> Result<(), SimError>,
    ) -> Result<Completion, CsepError> {
        let (request, expected_rows) = Frame::channel_job(&job)?;
        let mut mask = wire::ANALOG | wire::CHANNELS;
        if matches!(
            job.analysis,
            Analysis::DcSweep { .. } | Analysis::LinearAc { .. }
        ) {
            mask |= wire::SWEEP;
        }
        self.run(
            request,
            mask,
            None,
            timeout,
            stop,
            |connection, deadline, stop| {
                let mut stream = ChannelStream::new(&job, expected_rows);
                let (count, failure) = loop {
                    match stream.receive(connection.next_frame(deadline, stop)?)? {
                        ChannelUpdate::Rows(rows) => on_rows(&rows)?,
                        ChannelUpdate::Terminal(count, failure) => break (count, failure),
                    }
                };
                connection.input.take();
                connection.finish(deadline, stop)?;
                if let Some((status, diagnostic)) = failure {
                    return Err(CsepError::Native { status, diagnostic });
                }
                Ok(Completion {
                    sample_count: count,
                })
            },
        )
    }

    /// Row and event chunks are provisional until terminal validation and reap.
    pub fn run_models(
        &self,
        job: ModelJob<'_>,
        timeout: Duration,
        stop: &AtomicBool,
        mut on_rows: impl FnMut(&[ModelRow]) -> Result<(), SimError>,
        mut on_events: impl FnMut(&[ModelEvent]) -> Result<(), SimError>,
    ) -> Result<ModelCompletion, CsepError> {
        let profile = self.models.as_ref().ok_or(SimError::BackendUnavailable)?;
        let mask = match job.analysis {
            Analysis::OperatingPoint => wire::ANALOG | wire::NUMERICAL,
            Analysis::Transient { .. } if job.channels.is_empty() => wire::DIGITAL,
            Analysis::Transient { .. } => wire::ANALOG | wire::DIGITAL | wire::MIXED,
            _ => return Err(SimError::UnsupportedGraphFeature.into()),
        };
        self.run(
            Frame::model_job(&job)?,
            mask,
            Some(profile),
            timeout,
            stop,
            |connection, deadline, stop| {
                let mut stream = ModelStream::new(&job);
                let (completion, failure) = loop {
                    match stream.receive(connection.next_frame(deadline, stop)?)? {
                        ModelUpdate::Rows(rows) => on_rows(&rows)?,
                        ModelUpdate::Events(events) => on_events(&events)?,
                        ModelUpdate::Terminal(completion, failure) => break (completion, failure),
                    }
                };
                connection.input.take();
                connection.finish(deadline, stop)?;
                if let Some((status, diagnostic)) = failure {
                    return Err(CsepError::Native { status, diagnostic });
                }
                Ok(completion)
            },
        )
    }

    fn run<T>(
        &self,
        request: Frame,
        capabilities: u32,
        profile: Option<&ModelProfile>,
        timeout: Duration,
        stop: &AtomicBool,
        stream: impl FnOnce(&mut Connection, Instant, &AtomicBool) -> Result<T, CsepError>,
    ) -> Result<T, CsepError> {
        self.ensure_available()?;
        let deadline = Instant::now() + timeout.min(MAX_JOB_TIMEOUT);
        check_live(deadline, stop)?;
        let (run_id, generation) = (request.run_id, request.generation);
        self.ensure_available()?;
        let mut connection = self.start(profile, deadline, stop)?;
        let mut job_queued = false;
        let result = (|| {
            connection.send(Frame::hello_for(capabilities))?;
            connection
                .next_frame(deadline, stop)?
                .ack_for(capabilities)?;
            connection.send(request)?;
            job_queued = true;
            stream(&mut connection, deadline, stop)
        })();
        if result.is_err() {
            if job_queued
                && matches!(
                    result,
                    Err(CsepError::Hardware(SimError::Cancelled | SimError::Timeout))
                )
                && let Some(input) = &connection.input
            {
                let _ = input.try_send(Frame::cancel_ids(run_id, generation));
                connection.input.take();
                let grace = Instant::now() + CANCEL_GRACE;
                while matches!(connection.child.try_wait(), Ok(None)) && Instant::now() < grace {
                    thread::sleep(POLL);
                }
            }
            if matches!(result, Err(CsepError::Hardware(SimError::SafeStateFailed))) {
                self.quarantine();
            }
            self.confirm_cleanup(connection.close())?;
        }
        result
    }
}

fn load_model_package(profile: &ModelProfile) -> Result<TrustedModelPackage, SimError> {
    TrustedModelPackage::load(
        &profile.root,
        &profile.catalog_sha256,
        &profile.bindings_sha256,
    )
    .map_err(|_| SimError::BackendIdentityMismatch)
}

struct Connection {
    child: Child,
    input: Option<SyncSender<Frame>>,
    output: Option<Receiver<Result<Option<Frame>, SimError>>>,
    writer: Option<JoinHandle<()>>,
    reader: Option<JoinHandle<()>>,
    #[cfg(windows)]
    _launch_handles: Vec<std::fs::File>,
}

#[cfg(windows)]
fn lock_launch_files(worker: &Worker, native: &Worker) -> Result<Vec<std::fs::File>, SimError> {
    use std::{
        fs::OpenOptions,
        os::windows::fs::{MetadataExt, OpenOptionsExt},
    };
    const SHARE_READ: u32 = 1;
    const BACKUP_SEMANTICS: u32 = 0x0200_0000;
    const OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    const REPARSE_POINT: u32 = 0x0400;
    // Deny replacement of each directory before opening the binaries it contains.
    let ancestors: Vec<_> = worker.executable().ancestors().skip(1).collect();
    let mut handles = Vec::with_capacity(ancestors.len() + 2);
    for directory in ancestors.into_iter().rev() {
        let file = OpenOptions::new()
            .read(true)
            .share_mode(SHARE_READ)
            .custom_flags(BACKUP_SEMANTICS | OPEN_REPARSE_POINT)
            .open(directory)
            .map_err(|_| SimError::BackendUnavailable)?;
        let metadata = file.metadata().map_err(|_| SimError::BackendUnavailable)?;
        if !metadata.is_dir() || metadata.file_attributes() & REPARSE_POINT != 0 {
            return Err(SimError::BackendUnavailable);
        }
        handles.push(file);
    }
    handles.push(worker.lock_verified()?);
    handles.push(native.lock_verified()?);
    Ok(handles)
}

impl Connection {
    fn start(
        worker: &Worker,
        native: &Worker,
        profile: Option<&ModelProfile>,
        deadline: Instant,
        stop: &AtomicBool,
    ) -> Result<Self, SimError> {
        #[cfg(windows)]
        let launch_handles = lock_launch_files(worker, native)?;
        #[cfg(not(windows))]
        {
            worker.verify_identity()?;
            native.verify_identity()?;
        }
        check_live(deadline, stop)?;
        let mut command = Command::new(worker.executable());
        if let Some(profile) = profile {
            command
                .arg("--csep-models")
                .arg(&profile.root)
                .arg(&profile.module)
                .arg(&profile.module_sha256);
            if let Some(numerical) = &profile.numerical {
                command.arg(numerical);
            }
        } else {
            command.arg("--csep");
        }
        command
            .env_clear()
            .env("OMP_NUM_THREADS", "1")
            .env("OMP_THREAD_LIMIT", "1")
            .current_dir(
                worker
                    .executable()
                    .parent()
                    .ok_or(SimError::BackendUnavailable)?,
            )
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x08000000;
            command.creation_flags(CREATE_NO_WINDOW);
            if let Some(system_root) = std::env::var_os("SystemRoot") {
                command.env("SystemRoot", system_root);
            }
        }

        let mut connection = Self {
            child: command.spawn().map_err(|_| SimError::BackendUnavailable)?,
            input: None,
            output: None,
            writer: None,
            reader: None,
            #[cfg(windows)]
            _launch_handles: launch_handles,
        };
        let reaction = connection.start_io();
        if let Err(error) = reaction {
            connection.close()?;
            return Err(error);
        }
        Ok(connection)
    }

    fn start_io(&mut self) -> Result<(), SimError> {
        let mut stdin = self.child.stdin.take().ok_or(SimError::DriverError)?;
        let mut stdout = self.child.stdout.take().ok_or(SimError::DriverError)?;
        let (input, outgoing) = mpsc::sync_channel::<Frame>(1);
        self.writer = Some(
            thread::Builder::new()
                .name("cirnet-csep-writer".into())
                .spawn(move || {
                    while let Ok(frame) = outgoing.recv() {
                        if frame.write_to(&mut stdin).is_err() {
                            break;
                        }
                    }
                })
                .map_err(|_| SimError::DriverError)?,
        );
        self.input = Some(input);
        let (incoming, output) = mpsc::sync_channel(1);
        self.reader = Some(
            thread::Builder::new()
                .name("cirnet-csep-reader".into())
                .spawn(move || {
                    loop {
                        let frame = Frame::read_from(&mut stdout);
                        let finished = !matches!(frame, Ok(Some(_)));
                        if incoming.send(frame).is_err() || finished {
                            break;
                        }
                    }
                })
                .map_err(|_| SimError::DriverError)?,
        );
        self.output = Some(output);
        Ok(())
    }

    fn send(&self, frame: Frame) -> Result<(), SimError> {
        self.input
            .as_ref()
            .ok_or(SimError::DriverError)?
            .try_send(frame)
            .map_err(|_| SimError::DriverError)
    }

    fn receive(&self, deadline: Instant, stop: &AtomicBool) -> Result<Option<Frame>, SimError> {
        let output = self.output.as_ref().ok_or(SimError::DriverError)?;
        loop {
            check_live(deadline, stop)?;
            match output.recv_timeout(deadline.saturating_duration_since(Instant::now()).min(POLL))
            {
                Ok(frame) => {
                    check_live(deadline, stop)?;
                    return frame;
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return Err(SimError::DriverError),
            }
        }
    }

    fn next_frame(&self, deadline: Instant, stop: &AtomicBool) -> Result<Frame, SimError> {
        self.receive(deadline, stop)?
            .ok_or(SimError::ProtocolMismatch)
    }

    fn finish(&mut self, deadline: Instant, stop: &AtomicBool) -> Result<(), SimError> {
        if self.receive(deadline, stop)?.is_some() {
            return Err(SimError::ProtocolMismatch);
        }
        loop {
            check_live(deadline, stop)?;
            if let Some(status) = self
                .child
                .try_wait()
                .map_err(|_| SimError::SafeStateFailed)?
            {
                if !status.success() {
                    return Err(SimError::DriverError);
                }
                self.close()?;
                return check_live(deadline, stop);
            }
            thread::sleep(POLL);
        }
    }

    fn close(&mut self) -> Result<(), SimError> {
        self.input.take();
        self.output.take();
        let deadline = Instant::now() + REAP_TIMEOUT;
        terminate_child(&mut self.child, deadline)?;
        for thread in [&mut self.writer, &mut self.reader] {
            while thread.as_ref().is_some_and(|handle| !handle.is_finished()) {
                if Instant::now() >= deadline {
                    return Err(SimError::SafeStateFailed);
                }
                std::thread::sleep(POLL);
            }
            if let Some(handle) = thread.take() {
                handle.join().map_err(|_| SimError::SafeStateFailed)?;
            }
        }
        Ok(())
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        let _ = self.close();
    }
}

fn check_live(deadline: Instant, stop: &AtomicBool) -> Result<(), SimError> {
    if stop.load(Ordering::Acquire) {
        return Err(SimError::Cancelled);
    }
    if Instant::now() >= deadline {
        return Err(SimError::Timeout);
    }
    Ok(())
}
