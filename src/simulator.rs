//! Compile circuit plans and supervise the selected simulation backend.

mod compiler;
pub mod csep;
mod csep_plan;
mod csep_station;
mod native_models;
mod physical;
mod process;
mod protocol;

use cirnet_contracts_native::validation::Registry;
use compiler::{Catalog, Plan};
pub use native_models::{TrustedModel, TrustedModelPackage};
use process::{Pool, Worker};
use protocol::Inputs;
use serde_json::{Value, json};
use std::{
    fmt,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};

const RUN_TIMEOUT: Duration = Duration::from_secs(10);
const PREVIEW_TIMEOUT: Duration = Duration::from_secs(2);
const HELD_CLOCK: &str =
    "Static DC preview holds clocks at their initial level; use virtual capture for waveforms.";
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SimError {
    AnalogUnavailable,
    BackendIdentityMismatch,
    BackendUnavailable,
    Cancelled,
    CaptureLimit,
    DriverError,
    EventLimit,
    GraphLimit,
    MixedSignalUnavailable,
    Singular,
    NonConvergent,
    UnboundModel,
    UnsupportedGraphFeature,
    NotImplemented,
    ProtocolMismatch,
    ResourceConflict,
    SafeStateFailed,
    Timeout,
    Unexecutable,
}

impl SimError {
    pub fn code(self) -> &'static str {
        match self {
            Self::AnalogUnavailable => "ANALOG_UNAVAILABLE",
            Self::BackendIdentityMismatch => "BACKEND_IDENTITY_MISMATCH",
            Self::BackendUnavailable => "BACKEND_UNAVAILABLE",
            Self::Cancelled => "CANCELLED",
            Self::CaptureLimit => "CAPTURE_LIMIT",
            Self::DriverError => "DRIVER_ERROR",
            Self::EventLimit => "EVENT_LIMIT",
            Self::GraphLimit => "GRAPH_LIMIT",
            Self::MixedSignalUnavailable => "MIXED_SIGNAL_UNAVAILABLE",
            Self::Singular => "SINGULAR_MATRIX",
            Self::NonConvergent => "NONCONVERGENT",
            Self::UnboundModel => "UNBOUND_NATIVE_MODEL",
            Self::UnsupportedGraphFeature => "UNSUPPORTED_GRAPH_FEATURE",
            Self::NotImplemented => "NOT_IMPLEMENTED",
            Self::ProtocolMismatch => "PROTOCOL_MISMATCH",
            Self::ResourceConflict => "RESOURCE_CONFLICT",
            Self::SafeStateFailed => "SAFE_STATE_FAILED",
            Self::Timeout => "TIMEOUT",
            Self::Unexecutable => "UNEXECUTABLE",
        }
    }
}

impl fmt::Display for SimError {
    fn fmt(&self, output: &mut fmt::Formatter<'_>) -> fmt::Result {
        output.write_str(self.code())
    }
}

impl std::error::Error for SimError {}

#[derive(Clone)]
pub struct CompiledPlan {
    owner: u64,
    generation: u64,
    plan: BackendPlan,
}

impl CompiledPlan {
    pub fn has_endpoint(&self, name: &str) -> bool {
        match &self.plan {
            BackendPlan::Legacy(plan) => plan.ids.contains_key(name),
            BackendPlan::Csep(plan) => plan.events.contains_key(name),
        }
    }
}

#[derive(Clone)]
enum BackendPlan {
    Legacy(Arc<Plan>),
    Csep(Arc<csep_plan::Plan>),
}

pub(crate) enum Execution {
    Json(Value),
    Capture(csep_station::DigitalCapture),
}

impl Execution {
    fn into_json(self) -> Result<Value, SimError> {
        match self {
            Self::Json(value) => Ok(value),
            Self::Capture(capture) => capture.into_json(),
        }
    }
}

enum Backend {
    Legacy {
        worker: Worker,
        catalog: Catalog,
    },
    Csep {
        worker: csep::CsepWorker,
        models: TrustedModelPackage,
    },
}

pub struct Simulator {
    identity: u64,
    backend: Backend,
    registry: Arc<Registry>,
    run: Pool,
    preview: Pool,
    closed: AtomicBool,
}

impl Simulator {
    pub fn new(
        worker: PathBuf,
        sha256: &str,
        slots: usize,
        contracts_root: &Path,
        registry: Arc<Registry>,
    ) -> Result<Self, SimError> {
        Self::with_backend(
            slots,
            registry,
            Backend::Legacy {
                worker: Worker::new(worker, sha256)?,
                catalog: Catalog::load(contracts_root)?,
            },
        )
    }

    pub fn new_csep_candidate(
        worker: csep::CsepWorker,
        slots: usize,
        _contracts_root: &Path,
        registry: Arc<Registry>,
    ) -> Result<Self, SimError> {
        let models = worker.model_package()?;
        worker.check_model_profile(PREVIEW_TIMEOUT)?;
        Self::with_backend(slots, registry, Backend::Csep { worker, models })
    }

    fn with_backend(
        slots: usize,
        registry: Arc<Registry>,
        backend: Backend,
    ) -> Result<Self, SimError> {
        if !(1..=128).contains(&slots) {
            return Err(SimError::ResourceConflict);
        }
        Ok(Self {
            identity: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            backend,
            registry,
            run: Pool::new(slots),
            preview: Pool::new(1),
            closed: AtomicBool::new(false),
        })
    }

    pub fn with_native_model_bindings(mut self, path: &Path, sha256: &str) -> Result<Self, String> {
        let Backend::Legacy { catalog, .. } = &mut self.backend else {
            return Err("Select CSEP model bindings through the trusted model package".into());
        };
        catalog.load_native_models(path, sha256)?;
        self.identity = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        Ok(self)
    }

    fn compile_for(&self, graph: &Value, preview: bool) -> Result<CompiledPlan, SimError> {
        if self.closed.load(Ordering::Acquire) {
            return Err(SimError::BackendUnavailable);
        }
        let plan = match &self.backend {
            Backend::Legacy { catalog, .. } => {
                BackendPlan::Legacy(Arc::new(compiler::compile(graph, catalog, preview)?))
            }
            Backend::Csep { models, .. } => {
                BackendPlan::Csep(Arc::new(csep_plan::compile(graph, models)?))
            }
        };
        Ok(CompiledPlan {
            owner: self.identity,
            generation: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            plan,
        })
    }

    pub fn compile(&self, graph: &Value) -> Result<CompiledPlan, SimError> {
        self.compile_for(graph, false)
    }

    pub fn execute(
        &self,
        plan: &CompiledPlan,
        config: &Value,
        vectors: &Value,
        clock: &Value,
        inputs: &Value,
        cancel: &AtomicBool,
    ) -> Result<Value, SimError> {
        self.execute_station(plan, config, vectors, clock, inputs, cancel)?
            .into_json()
    }

    pub(crate) fn execute_station(
        &self,
        plan: &CompiledPlan,
        config: &Value,
        vectors: &Value,
        clock: &Value,
        inputs: &Value,
        cancel: &AtomicBool,
    ) -> Result<Execution, SimError> {
        self.execute_for(
            plan,
            Inputs {
                config,
                vectors,
                clock,
                levels: inputs,
                preview: false,
            },
            cancel,
        )
    }

    fn execute_for(
        &self,
        compiled: &CompiledPlan,
        input: Inputs<'_>,
        cancel: &AtomicBool,
    ) -> Result<Execution, SimError> {
        if compiled.owner != self.identity {
            return Err(SimError::BackendIdentityMismatch);
        }
        if self.closed.load(Ordering::Acquire) {
            return Err(SimError::BackendUnavailable);
        }
        if cancel.load(Ordering::Acquire) {
            return Err(SimError::Cancelled);
        }
        let (pool, timeout) = if input.preview {
            (&self.preview, PREVIEW_TIMEOUT)
        } else {
            (&self.run, RUN_TIMEOUT)
        };
        pool.with_lane(|lane| {
            let request_id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
            let (worker, plan) = match (&self.backend, &compiled.plan) {
                (Backend::Legacy { worker, .. }, BackendPlan::Legacy(plan)) => (worker, plan),
                (Backend::Csep { worker, .. }, BackendPlan::Csep(plan)) => {
                    let output = csep_station::execute(
                        worker,
                        plan,
                        &self.registry,
                        &input,
                        (request_id, compiled.generation),
                        timeout,
                        cancel,
                    )?;
                    if cancel.load(Ordering::Acquire) {
                        return Err(SimError::Cancelled);
                    }
                    if self.closed.load(Ordering::Acquire) {
                        return Err(SimError::BackendUnavailable);
                    }
                    return Ok(output);
                }
                _ => return Err(SimError::BackendIdentityMismatch),
            };
            let request = protocol::request(
                plan,
                &self.registry,
                &input,
                compiled.generation,
                request_id,
                cancel,
            )?;
            let response = lane.exchange(worker, request.frame, timeout, cancel, &self.closed)?;
            let result = protocol::reply(
                &response,
                plan,
                compiled.generation,
                request_id,
                request.duration,
                &request.probes,
            );
            if cancel.load(Ordering::Acquire) {
                lane.discard()?;
                return Err(SimError::Cancelled);
            }
            if self.closed.load(Ordering::Acquire) {
                lane.discard()?;
                return Err(SimError::BackendUnavailable);
            }
            if result == Err(SimError::ProtocolMismatch) {
                lane.discard()?;
            }
            result.map(Execution::Json)
        })
    }

    /// Prepare the dedicated preview lane before a Windows service reports readiness.
    #[cfg(windows)]
    pub fn prepare_preview(&self) -> Result<(), SimError> {
        // Create the verified process before the timed exchange. The empty graph
        // prepares the preview validators and proves that the child can reply.
        let Backend::Legacy { worker, .. } = &self.backend else {
            return Ok(());
        };
        self.preview.with_lane(|lane| lane.connect(worker))?;
        self.preview(&json!({
            "schema_version": "1.3",
            "circuit_id": "preview-readiness",
            "provenance": {
                "kind": "native",
                "project_id": "preview",
                "manifest_sha256": "0".repeat(64),
                "schematic_id": "preview",
                "resources": [{"id":"preview","kind":"schematic","sha256":"0".repeat(64)}]
            },
            "instances": [],
            "nets": [],
        }))?;
        Ok(())
    }

    pub fn preview(&self, graph: &Value) -> Result<Value, SimError> {
        let plan = self.compile_for(graph, true)?;
        let config = json!({"signals":[], "duration_ns":0, "max_events":10_000});
        let input = Inputs {
            config: &config,
            vectors: &Value::Null,
            clock: &Value::Null,
            levels: &Value::Null,
            preview: true,
        };
        let capture = self
            .execute_for(&plan, input, &AtomicBool::new(false))?
            .into_json()?;
        let mut diagnostics = capture["diagnostics"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        if matches!(&plan.plan, BackendPlan::Legacy(plan) if !plan.clocks.is_empty()) {
            diagnostics.push(json!(HELD_CLOCK));
        }
        Ok(json!({
            "device_states":capture.get("device_states").cloned().unwrap_or_else(|| json!({})),
            "pin_values":capture.get("pin_values").cloned().unwrap_or_else(|| json!({})),
            "diagnostics":diagnostics,
        }))
    }

    pub fn shutdown(&self) -> Result<(), SimError> {
        self.closed.store(true, Ordering::Release);
        let run = self.run.close();
        let preview = self.preview.close();
        run.and(preview)?;
        match &self.backend {
            Backend::Legacy { .. } => Ok(()),
            Backend::Csep { worker, .. } => worker.ensure_available(),
        }
    }
}
