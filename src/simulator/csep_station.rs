use super::{
    SimError,
    csep::{Analysis, CsepError, CsepWorker, ModelEvent, ModelJob, NativeStatus, Placement},
    csep_plan::Plan,
    protocol::{Inputs, transport_integer},
};
use cirnet_contracts_native::validation::Registry;
use serde_json::{Map, Value, json};
use std::{collections::BTreeSet, sync::atomic::AtomicBool, time::Duration};

const MAX_PROBES: usize = 16;
const MAX_POINTS: u32 = 100_000;
const MAX_EVENTS: u32 = 100_000;
const PREVIEW_SECONDS: f64 = 100e-9;
const NOMINAL_STEP: f64 = 0.2e-9;

pub(super) fn execute(
    worker: &CsepWorker,
    plan: &Plan,
    registry: &Registry,
    input: &Inputs<'_>,
    job: (u64, u64),
    timeout: Duration,
    cancel: &AtomicBool,
) -> Result<Value, SimError> {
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
    let mut events = Vec::new();
    let completion = worker
        .run_models(
            ModelJob {
                run_id: job.0,
                generation: job.1,
                deck: &plan.deck,
                channels: &[],
                event_names: &event_names,
                placements: &placements,
                sample_limit: MAX_POINTS,
                event_limit,
                analysis: Analysis::Transient { step, stop },
            },
            timeout,
            cancel,
            |_| Err(SimError::ProtocolMismatch),
            |chunk| {
                if events.len() + chunk.len() > event_limit as usize {
                    return Err(SimError::EventLimit);
                }
                events.extend_from_slice(chunk);
                Ok(())
            },
        )
        .map_err(simulation_error)?;
    if completion.event_count as usize != events.len() || completion.sample_count != 0 {
        return Err(SimError::ProtocolMismatch);
    }

    if input.preview {
        let mut values = Map::new();
        for event in &events {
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
        return Ok(json!({"device_states": {}, "pin_values": values, "diagnostics": []}));
    }
    digital_capture(events, &chosen, duration)
}

fn digital_capture(
    mut events: Vec<ModelEvent>,
    chosen: &[&str],
    duration: u64,
) -> Result<Value, SimError> {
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
        samples.push(
            json!({"signal": chosen[channel], "time_ns": ns, "value": logic_value(event.state)?}),
        );
    }
    if last.contains(&None) {
        return Err(SimError::ProtocolMismatch);
    }
    Ok(json!({"available": true, "state": "COMPLETE", "duration_ns": duration, "samples": samples}))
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
        let payload = capture::encode_digital(&result["samples"], &result["duration_ns"]).unwrap();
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
