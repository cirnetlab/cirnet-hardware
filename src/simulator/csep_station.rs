use super::{
    Execution, SimError,
    csep::{
        Analysis, CsepError, CsepWorker, ModelEvent, ModelJob, NativeStatus, Observation,
        ObservationKind, Placement,
    },
    csep_plan::Plan,
    protocol::{Inputs, transport_integer},
};
use cirnet_contracts_native::{
    capture::{DigitalEncoder, DigitalEvent},
    validation::Registry,
};
use serde_json::{Map, Value, json};
use std::{collections::BTreeSet, sync::atomic::AtomicBool, time::Duration};

const MAX_PROBES: usize = 16;
const MAX_POINTS: u32 = 100_000;
const MAX_EVENTS: u32 = 100_000;
const PREVIEW_SECONDS: f64 = 100e-9;
const NOMINAL_STEP: f64 = 0.2e-9;

pub(crate) struct DigitalCapture {
    signals: Vec<String>,
    pub(crate) duration_ns: u64,
    events: Vec<DigitalEvent>,
}

impl DigitalCapture {
    pub(crate) fn encode(
        &self,
        aliases: &[(String, String)],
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
        for event in &self.events {
            encoder
                .push(*event)
                .map_err(|_| SimError::ProtocolMismatch)?;
        }
        encoder.finish().map_err(|_| SimError::ProtocolMismatch)
    }

    pub(super) fn into_json(self) -> Result<Value, SimError> {
        let samples: Vec<_> = self
            .events
            .iter()
            .map(|event| {
                Ok(json!({
                    "signal": self.signals[event.channel],
                    "time_ns": event.time_ns,
                    "value": logic_value(event.state)?,
                }))
            })
            .collect::<Result<_, _>>()?;
        Ok(
            json!({"available":true,"state":"COMPLETE","duration_ns":self.duration_ns,"samples":samples}),
        )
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
    let mut native_events = Vec::new();
    let mut physical_events = Vec::new();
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
                            if physical_events.len() >= event_limit as usize {
                                return Err(SimError::EventLimit);
                            }
                            physical_events.push(ModelEvent {
                                seconds: row.seconds,
                                channel: *channel,
                                state,
                                strength: 0,
                            });
                            *last = Some(state);
                        }
                    }
                }
                Ok(())
            },
            |chunk| {
                native_count += chunk.len();
                native_events.extend(
                    chunk
                        .iter()
                        .filter(|event| {
                            !plan
                                .electrical
                                .contains_key(chosen[usize::from(event.channel)])
                        })
                        .copied(),
                );
                if native_events.len() > event_limit as usize {
                    return Err(SimError::EventLimit);
                }
                Ok(())
            },
        )
        .map_err(simulation_error)?;
    if completion.event_count as usize != native_count || completion.sample_count as usize != rows {
        return Err(SimError::ProtocolMismatch);
    }
    if native_events.len() + physical_events.len() > event_limit as usize {
        return Err(SimError::EventLimit);
    }
    native_events.append(&mut physical_events);

    if input.preview {
        let mut values = Map::new();
        for event in &native_events {
            if event.seconds == 0.0 {
                values.insert(
                    chosen[usize::from(event.channel)].to_owned(),
                    logic_value(event.state)?,
                );
            }
        }
        if values.len() != chosen.len() {
            return Err(SimError::ProtocolMismatch);
        }
        return Ok(Execution::Json(
            json!({"device_states": {}, "pin_values": values, "diagnostics": []}),
        ));
    }
    digital_capture(native_events, &chosen, duration).map(Execution::Capture)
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

fn digital_capture(
    mut events: Vec<ModelEvent>,
    chosen: &[&str],
    duration: u64,
) -> Result<DigitalCapture, SimError> {
    // NCAP1 carries integer ns. Order first by the original solver time so
    // multiple transitions rounding to the same ns retain their order.
    events.sort_by(|a, b| {
        a.seconds
            .total_cmp(&b.seconds)
            .then(a.channel.cmp(&b.channel))
    });
    let mut samples = Vec::with_capacity(events.len());
    let mut last = vec![None; chosen.len()];
    for event in events {
        if duration == 0 && event.seconds > 0.0 {
            continue;
        }
        let channel = usize::from(event.channel);
        let ns = (event.seconds * 1e9).round() as u64;
        if ns > duration || last[channel].is_none() && event.seconds != 0.0 {
            return Err(SimError::ProtocolMismatch);
        }
        if last[channel] == Some(event.state) {
            continue; // NCAP1 carries logic values but not drive strength.
        }
        last[channel] = Some(event.state);
        samples.push(DigitalEvent {
            channel,
            time_ns: ns,
            state: event.state,
        });
    }
    if last.contains(&None) {
        return Err(SimError::ProtocolMismatch);
    }
    Ok(DigitalCapture {
        signals: chosen.iter().map(|signal| (*signal).to_owned()).collect(),
        duration_ns: duration,
        events: samples,
    })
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
        let event = |seconds, channel, state| ModelEvent {
            seconds,
            channel,
            state,
            strength: 0,
        };
        let result = digital_capture(
            vec![
                event(0.0, 1, 0),
                event(0.0, 0, 0),
                event(29.5e-9, 0, 2),
                event(29.85e-9, 0, 1),
            ],
            &["chip.3", "chip.6"],
            100,
        )
        .unwrap();
        let (payload, count) = result.encode(&[]).unwrap();
        assert_eq!(count, 4);
        let json = result.into_json().unwrap();
        assert_eq!(
            payload,
            capture::encode_digital(&json["samples"], &json["duration_ns"]).unwrap()
        );
        let decoded = capture::decode_digital(&payload).unwrap();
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
