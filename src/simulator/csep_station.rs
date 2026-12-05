use super::{
    Execution, SimError,
    csep::{
        Analysis, CsepError, CsepWorker, ModelJob, NativeStatus, Observation, ObservationKind,
        Placement, capture::EventSpool,
    },
    csep_plan::Plan,
    protocol::{Inputs, transport_integer},
};
use cirnet_contracts_native::{
    capture::{DigitalEncoder, DigitalEvent},
    validation::Registry,
};
use serde_json::{Map, Value, json};
use std::{cell::RefCell, collections::BTreeSet, sync::atomic::AtomicBool, time::Duration};

const MAX_PROBES: usize = 16;
const MAX_POINTS: u32 = 100_000;
const MAX_EVENTS: u32 = 100_000;
const PREVIEW_SECONDS: f64 = 100e-9;
const NOMINAL_STEP: f64 = 0.2e-9;

pub(crate) struct DigitalCapture {
    signals: Vec<String>,
    pub(crate) duration_ns: u64,
    events: EventSpool,
}

impl DigitalCapture {
    pub(crate) fn encode(
        self,
        aliases: &[(String, String)],
        stop: &AtomicBool,
    ) -> Result<(Vec<u8>, usize), SimError> {
        let signals: Vec<_> = self
            .signals
            .iter()
            .map(|port| {
                aliases
                    .iter()
                    .rev()
                    .find(|(_, value)| value == port)
                    .map_or_else(|| port.clone(), |(alias, _)| alias.clone())
            })
            .collect();
        let mut encoder = DigitalEncoder::new(&signals, self.duration_ns)
            .map_err(|_| SimError::ProtocolMismatch)?;
        self.visit(stop, |event| {
            encoder.push(event).map_err(|_| SimError::ProtocolMismatch)
        })?;
        encoder.finish().map_err(|_| SimError::ProtocolMismatch)
    }

    pub(super) fn into_json(self) -> Result<Value, SimError> {
        let duration = self.duration_ns;
        let signals = self.signals.clone();
        let mut samples = Vec::new();
        self.visit(&AtomicBool::new(false), |event| {
            samples.push(json!({
                "signal": signals[event.channel],
                "time_ns": event.time_ns,
                "value": logic_value(event.state)?,
            }));
            Ok(())
        })?;
        Ok(json!({"available":true,"state":"COMPLETE","duration_ns":duration,"samples":samples}))
    }

    fn visit(
        self,
        stop: &AtomicBool,
        mut output: impl FnMut(DigitalEvent) -> Result<(), SimError>,
    ) -> Result<(), SimError> {
        let mut last = vec![None; self.signals.len()];
        let duration = self.duration_ns;
        self.events.visit(stop, |event| {
            if duration == 0 && event.seconds > 0.0 {
                return Ok(());
            }
            let channel = usize::from(event.channel);
            let ns = (event.seconds * 1e9).round() as u64;
            if ns > duration || last[channel].is_none() && event.seconds != 0.0 {
                return Err(SimError::ProtocolMismatch);
            }
            if last[channel] != Some(event.state) {
                output(DigitalEvent {
                    channel,
                    time_ns: ns,
                    state: event.state,
                })?;
                last[channel] = Some(event.state);
            }
            Ok(())
        })?;
        if last.contains(&None) {
            return Err(SimError::ProtocolMismatch);
        }
        Ok(())
    }
}

enum Provisional {
    Preview {
        states: Vec<Option<u8>>,
        remaining: u32,
    },
    Run(EventSpool),
}

impl Provisional {
    fn push(
        &mut self,
        channel: u16,
        seconds: f64,
        state: u8,
        strength: u8,
    ) -> Result<(), SimError> {
        match self {
            Self::Preview { states, remaining } => {
                *remaining = remaining.checked_sub(1).ok_or(SimError::EventLimit)?;
                if seconds == 0.0 {
                    states[usize::from(channel)] = Some(state);
                }
                Ok(())
            }
            Self::Run(events) => events.push(channel, seconds, state, strength),
        }
    }
}

pub(super) fn execute(
    worker: &CsepWorker,
    plan: &Plan,
    registry: &Registry,
    input: &Inputs<'_>,
    job: (u64, u64),
    timeout: Duration,
    cancel: &AtomicBool,
) -> Result<Execution, SimError> {
    if !(input.vectors.is_null() || input.vectors.as_array().is_some_and(Vec::is_empty))
        || !(input.clock.is_null() || input.clock.as_object().is_some_and(Map::is_empty))
        || !(input.levels.is_null() || input.levels.as_object().is_some_and(Map::is_empty))
    {
        return Err(SimError::UnsupportedGraphFeature);
    }
    let config = registry
        .validate("CaptureConfiguration", "transport", input.config)
        .map_err(|_| SimError::Unexecutable)?;
    if config.get("trigger").is_some() {
        return Err(SimError::NotImplemented);
    }
    let signals = config["signals"].as_array().ok_or(SimError::Unexecutable)?;
    let chosen: Vec<_> = if signals.is_empty() {
        plan.events.keys().map(String::as_str).collect()
    } else {
        signals
            .iter()
            .map(|signal| signal.as_str().ok_or(SimError::Unexecutable))
            .collect::<Result<_, _>>()?
    };
    if chosen.is_empty() || chosen.len() > MAX_PROBES {
        return Err(SimError::CaptureLimit);
    }
    if chosen.iter().collect::<BTreeSet<_>>().len() != chosen.len() {
        return Err(SimError::Unexecutable);
    }
    let event_names = chosen
        .iter()
        .map(|name| {
            plan.events
                .get(*name)
                .map(String::as_str)
                .ok_or(SimError::UnsupportedGraphFeature)
        })
        .collect::<Result<Vec<_>, _>>()?;
    let duration = transport_integer(&config["duration_ns"]).ok_or(SimError::Unexecutable)?;
    let event_limit = config
        .get("max_events")
        .map_or(Some(u64::from(MAX_EVENTS)), transport_integer)
        .filter(|limit| *limit > 0 && *limit <= u64::from(MAX_EVENTS))
        .ok_or(SimError::EventLimit)? as u32;

    let placements: Vec<_> = plan
        .placements
        .iter()
        .map(|(model, nodes)| Placement {
            model: *model,
            nodes,
        })
        .collect();
    let stop = if duration == 0 {
        PREVIEW_SECONDS
    } else {
        duration as f64 * 1e-9
    };
    let step = NOMINAL_STEP.max(stop / 8_192.0);
    let mut probe_nodes = Vec::new();
    let mut electrical = Vec::new();
    for (channel, signal) in chosen.iter().enumerate() {
        if let Some(nodes) = plan.electrical.get(*signal) {
            let indices = nodes.map(|node| {
                if let Some(index) = probe_nodes.iter().position(|existing| *existing == node) {
                    index
                } else {
                    probe_nodes.push(node);
                    probe_nodes.len() - 1
                }
            });
            electrical.push((channel as u8, indices, None));
        }
    }
    if probe_nodes.len() > MAX_PROBES {
        return Err(SimError::CaptureLimit);
    }
    let names: Vec<_> = probe_nodes.iter().map(|node| format!("n{node}")).collect();
    let observations: Vec<_> = names
        .iter()
        .map(|name| Observation {
            kind: ObservationKind::Voltage,
            name,
        })
        .collect();
    let provisional = RefCell::new(if input.preview {
        Provisional::Preview {
            states: vec![None; chosen.len()],
            remaining: event_limit,
        }
    } else {
        Provisional::Run(EventSpool::new(
            &std::env::temp_dir(),
            chosen.len(),
            event_limit,
        )?)
    });
    let mut native_count = 0;
    let mut rows = 0;
    let completion = worker
        .run_models(
            ModelJob {
                run_id: job.0,
                generation: job.1,
                deck: &plan.deck,
                channels: &observations,
                event_names: &event_names,
                placements: &placements,
                sample_limit: MAX_POINTS,
                event_limit: if electrical.is_empty() {
                    event_limit
                } else {
                    MAX_EVENTS
                },
                analysis: Analysis::Transient { step, stop },
            },
            timeout,
            cancel,
            |chunk| {
                rows += chunk.len();
                for row in chunk {
                    for (channel, [output, supply], last) in &mut electrical {
                        let state = electrical_logic(row.values[*output].0, row.values[*supply].0);
                        if *last != Some(state) {
                            provisional.borrow_mut().push(
                                u16::from(*channel),
                                row.seconds,
                                state,
                                0,
                            )?;
                            *last = Some(state);
                        }
                    }
                }
                Ok(())
            },
            |chunk| {
                native_count += chunk.len();
                for event in chunk {
                    if !plan
                        .electrical
                        .contains_key(chosen[usize::from(event.channel)])
                    {
                        provisional.borrow_mut().push(
                            u16::from(event.channel),
                            event.seconds,
                            event.state,
                            event.strength,
                        )?;
                    }
                }
                Ok(())
            },
        )
        .map_err(simulation_error)?;
    if completion.event_count as usize != native_count || completion.sample_count as usize != rows {
        return Err(SimError::ProtocolMismatch);
    }
    match provisional.into_inner() {
        Provisional::Preview { states, .. } => {
            let mut values = Map::new();
            for (signal, state) in chosen.into_iter().zip(states) {
                values.insert(
                    signal.to_owned(),
                    logic_value(state.ok_or(SimError::ProtocolMismatch)?)?,
                );
            }
            Ok(Execution::Json(
                json!({"device_states": {}, "pin_values": values, "diagnostics": []}),
            ))
        }
        Provisional::Run(events) => Ok(Execution::Capture(DigitalCapture {
            signals: chosen.into_iter().map(str::to_owned).collect(),
            duration_ns: duration,
            events,
        })),
    }
}

fn electrical_logic(output: f64, supply: f64) -> u8 {
    // Use the educational model's power switch and rail-relative input thresholds.
    if supply <= 2.0 {
        2
    } else if output <= 0.3 * supply {
        0
    } else if output >= 0.7 * supply {
        1
    } else {
        2
    }
}

fn logic_value(state: u8) -> Result<Value, SimError> {
    match state {
        0 | 1 => Ok(json!(state)),
        2 => Ok(json!("X")),
        _ => Err(SimError::ProtocolMismatch),
    }
}

fn simulation_error(error: CsepError) -> SimError {
    match error {
        CsepError::Hardware(error) => error,
        CsepError::Native { status, .. } => match status {
            NativeStatus::Invalid => SimError::Unexecutable,
            NativeStatus::Unsupported => SimError::UnsupportedGraphFeature,
            NativeStatus::ResourceLimit => SimError::EventLimit,
            NativeStatus::Cancelled => SimError::Cancelled,
            NativeStatus::Timeout => SimError::Timeout,
            NativeStatus::Singular => SimError::Singular,
            NativeStatus::NonConvergent => SimError::NonConvergent,
            NativeStatus::Protocol | NativeStatus::Abi => SimError::ProtocolMismatch,
            NativeStatus::Containment => SimError::BackendUnavailable,
            NativeStatus::Failure | NativeStatus::State => SimError::DriverError,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cirnet_contracts_native::capture;

    #[test]
    fn keeps_native_event_order_when_ncap_rounds_onto_one_nanosecond() {
        let mut events = EventSpool::new(&std::env::temp_dir(), 2, 4).unwrap();
        for (seconds, channel, state) in
            [(0.0, 1, 0), (0.0, 0, 0), (29.5e-9, 0, 2), (29.85e-9, 0, 1)]
        {
            events.push(channel, seconds, state, 0).unwrap();
        }
        let result = DigitalCapture {
            duration_ns: 100,
            signals: vec!["chip.3".into(), "chip.6".into()],
            events,
        };
        let (payload, count) = result.encode(&[], &AtomicBool::new(false)).unwrap();
        assert_eq!(count, 4);
        let decoded = capture::decode_digital(&payload).unwrap();
        assert_eq!(
            payload,
            capture::encode_digital(&decoded["samples"], &decoded["duration_ns"]).unwrap()
        );
        assert_eq!(
            decoded["samples"],
            json!([
                {"signal":"chip.3","time_ns":0,"value":0},
                {"signal":"chip.6","time_ns":0,"value":0},
                {"signal":"chip.3","time_ns":30,"value":"X"},
                {"signal":"chip.3","time_ns":30,"value":1}
            ])
        );
    }
}
