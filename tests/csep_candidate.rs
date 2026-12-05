use cirnet_hardware_native::simulator::{
    SimError,
    csep::{
        AnalogJob, Analysis, ChannelJob, CsepError, CsepWorker, ModelEvent, ModelJob, ModelProfile,
        Observation, ObservationKind, Placement,
    },
};
use std::{
    path::PathBuf,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

const DECK: &str = "V1 in 0 9\nR1 in out 1000\nR2 out 0 2000\n";
const MODEL_DECK: &str = "Vdd n14 0 5\nVa n1 0 5\nVb n2 0 PULSE(0 5 2e-8 1e-9 1e-9 5e-8 1.5e-7)\nRload n3 n5 330\nRpull n3 0 100000";
const EVENTS: &[&str] = &["x1.x1.dy"];
const PLACEMENTS: &[Placement<'_>] = &[
    Placement {
        model: 1,
        nodes: &[1, 2, 3, 0, 0, 4, 0, 6, 0, 0, 7, 0, 0, 14],
    },
    Placement {
        model: 2,
        nodes: &[5, 0],
    },
];
const VOLTAGES: &[Observation<'_>] = &[
    Observation {
        kind: ObservationKind::Voltage,
        name: "n3",
    },
    Observation {
        kind: ObservationKind::Voltage,
        name: "n5",
    },
];
const CATALOG_PIN: &str = "88104d725c99feaa97377c2b088fc6ba71347ed9557e484ecb6202a030c19e6a";
const BINDINGS_PIN: &str = "5e0a62f2216612dd14c967c38a8674ca91814d6074f52422cd971ae10b818405";

#[test]
#[ignore = "requires the selected CSEP worker and sibling native library"]
fn selected_channel_job_preserves_dc_axis_and_complex_ac_values() {
    let (worker, worker_hash, native, native_hash) = paths();
    let worker = CsepWorker::new(worker, &worker_hash, native, &native_hash).unwrap();
    let channels = [
        Observation {
            kind: ObservationKind::Voltage,
            name: "out",
        },
        Observation {
            kind: ObservationKind::BranchCurrent,
            name: "V1",
        },
    ];
    let mut rows = Vec::new();
    let mut run = |analysis, deck, source| {
        rows.clear();
        let completion = worker
            .run_channels(
                ChannelJob {
                    run_id: 88,
                    generation: 3,
                    deck,
                    channels: &channels,
                    source,
                    sample_limit: 50,
                    analysis,
                },
                Duration::from_secs(5),
                &AtomicBool::new(false),
                |chunk| {
                    rows.extend_from_slice(chunk);
                    Ok(())
                },
            )
            .unwrap();
        assert_eq!(completion.sample_count as usize, rows.len());
        rows.clone()
    };
    let dc = run(
        Analysis::DcSweep {
            start: -3.0,
            stop: 3.0,
            step: 3.0,
        },
        DECK,
        Some("V1"),
    );
    assert_eq!(dc.len(), 3);
    for (row, axis) in dc.iter().zip([-3.0_f64, 0.0, 3.0]) {
        assert_eq!(row.axis, axis);
        assert_eq!(row.values[0].1, 0.0);
        assert_eq!(row.values[1].1, 0.0);
        assert!((row.values[0].0 - (axis * 2.0 / 3.0)).abs() < 1e-10);
        assert!((row.values[1].0 + axis / 3000.0).abs() < 1e-12);
    }
    let ac = run(
        Analysis::LinearAc {
            start: 1000.0,
            stop: 3000.0,
            points: 3,
        },
        "V1 in 0 0 AC 1\nR1 in out 1000\nC1 out 0 1e-7\n",
        None,
    );
    assert_eq!(ac.len(), 3);
    for (row, axis) in ac.iter().zip([1000.0_f64, 2000.0, 3000.0]) {
        assert_eq!(row.axis, axis);
        let omega_rc = std::f64::consts::TAU * axis * 1e-4;
        let real = 1.0 / (1.0 + omega_rc * omega_rc);
        let imag = -omega_rc * real;
        assert!((row.values[0].0 - real).abs() < 1e-10);
        assert!((row.values[0].1 - imag).abs() < 1e-10);
        assert!((row.values[1].0 + (1.0 - real) / 1000.0).abs() < 1e-12);
        assert!((row.values[1].1 - imag / 1000.0).abs() < 1e-12);
    }
}

fn paths() -> (PathBuf, String, PathBuf, String) {
    (
        std::env::var_os("CIRNET_NHSPICE_WORKER")
            .expect("selected worker")
            .into(),
        std::env::var("CIRNET_NHSPICE_WORKER_SHA256").expect("worker digest"),
        std::env::var_os("CIRNET_NHSPICE_NATIVE")
            .expect("selected sibling native library")
            .into(),
        std::env::var("CIRNET_NHSPICE_NATIVE_SHA256").expect("native digest"),
    )
}

fn worker_with_models() -> CsepWorker {
    let (worker, worker_hash, native, native_hash) = paths();
    CsepWorker::new(worker, &worker_hash, native, &native_hash)
        .unwrap()
        .with_models(ModelProfile {
            root: std::env::var_os("CIRNET_NHSPICE_MODELS")
                .expect("selected model package")
                .into(),
            catalog_sha256: CATALOG_PIN.into(),
            bindings_sha256: BINDINGS_PIN.into(),
            module: std::env::var_os("CIRNET_NHSPICE_CODE_MODEL")
                .expect("selected code model")
                .into(),
            module_sha256: std::env::var("CIRNET_NHSPICE_CODE_MODEL_SHA256")
                .expect("code model digest"),
            numerical: None,
        })
        .unwrap()
}

fn model_job<'a>(channels: &'a [Observation<'a>], run_id: u64, stop: f64) -> ModelJob<'a> {
    ModelJob {
        run_id,
        generation: 17,
        deck: MODEL_DECK,
        sample_limit: 65_000,
        event_limit: 512,
        analysis: Analysis::Transient { step: 0.2e-9, stop },
        channels,
        event_names: EVENTS,
        placements: PLACEMENTS,
    }
}

fn assert_timeline(events: &[ModelEvent]) {
    let expected = [
        (0.0, 0),
        (29.5e-9, 2),
        (29.85e-9, 1),
        (80.5e-9, 2),
        (80.85e-9, 0),
    ];
    assert_eq!(events.len(), expected.len());
    for (event, (seconds, state)) in events.iter().zip(expected) {
        assert_eq!((event.channel, event.state, event.strength), (0, state, 0));
        assert!((event.seconds - seconds).abs() <= 0.03e-9);
    }
}

#[test]
#[ignore = "requires a hash-pinned NHSPICE worker, native library and model package"]
fn model_candidate_streams_digital_and_mixed_signal() {
    let worker = worker_with_models();
    let stop = AtomicBool::new(false);
    let mut events = Vec::new();
    let completion = worker
        .run_models(
            model_job(&[], 51, 120e-9),
            Duration::from_secs(5),
            &stop,
            |_| panic!("Digital capture must not contain analog rows"),
            |chunk| {
                assert!(events.len() + chunk.len() <= 512);
                events.extend_from_slice(chunk);
                Ok(())
            },
        )
        .unwrap();
    assert_eq!((completion.sample_count, completion.event_count), (0, 5));
    assert_timeline(&events);

    let mut rows = Vec::new();
    events.clear();
    let completion = worker
        .run_models(
            model_job(VOLTAGES, 52, 120e-9),
            Duration::from_secs(5),
            &stop,
            |chunk| {
                assert!(rows.len() + chunk.len() <= 1024);
                for row in chunk {
                    assert_eq!(row.values.len(), 2);
                    assert_eq!((row.values[0].1, row.values[1].1), (0.0, 0.0));
                    rows.push((row.seconds, row.values[0].0, row.values[1].0));
                }
                Ok(())
            },
            |chunk| {
                assert!(events.len() + chunk.len() <= 512);
                events.extend_from_slice(chunk);
                Ok(())
            },
        )
        .unwrap();
    assert_eq!(completion.sample_count as usize, rows.len());
    assert_eq!(completion.event_count, 5);
    assert!(rows.len() > 64);
    assert!(rows.windows(2).all(|pair| pair[0].0 < pair[1].0));
    assert!((rows.last().unwrap().0 - 120e-9).abs() < 1e-14);
    assert_timeline(&events);
    for (time, is_lit) in [(10e-9, false), (50e-9, true), (100e-9, false)] {
        let &(seconds, output, anode) = rows
            .iter()
            .min_by(|left, right| (left.0 - time).abs().total_cmp(&(right.0 - time).abs()))
            .unwrap();
        assert!((seconds - time).abs() <= 0.21e-9);
        if is_lit {
            assert!((1.5..2.5).contains(&anode));
            let current = (output - anode) / 330.0;
            assert!((0.007..0.010).contains(&current));
        } else {
            assert!(output.abs() < 1e-3 && anode.abs() < 1e-3);
        }
    }
}

#[test]
#[ignore = "requires a hash-pinned NHSPICE worker, native library and model package"]
fn stop_after_provisional_model_events_fences_the_capture() {
    let worker = worker_with_models();
    let stop = AtomicBool::new(false);
    let mut provisional_events = 0;
    #[cfg(windows)]
    let (worker_path, _, native_path, _) = paths();
    let result = worker.run_models(
        model_job(VOLTAGES, 53, 10e-6),
        Duration::from_secs(5),
        &stop,
        |_| Ok(()),
        |events| {
            #[cfg(windows)]
            {
                use std::{fs::OpenOptions, os::windows::fs::OpenOptionsExt};
                for path in [&worker_path, &native_path] {
                    assert_eq!(
                        OpenOptions::new()
                            .write(true)
                            .open(path)
                            .unwrap_err()
                            .raw_os_error(),
                        Some(32)
                    );
                }
                const DELETE_ACCESS: u32 = 0x0001_0000;
                const BACKUP_SEMANTICS: u32 = 0x0200_0000;
                assert_eq!(
                    OpenOptions::new()
                        .access_mode(DELETE_ACCESS)
                        .custom_flags(BACKUP_SEMANTICS)
                        .open(worker_path.parent().unwrap())
                        .unwrap_err()
                        .raw_os_error(),
                    Some(32)
                );
            }
            provisional_events += events.len();
            stop.store(true, Ordering::Release);
            Ok(())
        },
    );
    assert!(provisional_events > 0);
    assert!(matches!(
        result,
        Err(CsepError::Hardware(SimError::Cancelled))
    ));
}

#[test]
#[ignore = "requires a hash-pinned NHSPICE CSEP worker and sibling native library"]
fn stop_after_provisional_samples_fences_the_candidate_result() {
    let (worker, worker_hash, native, native_hash) = paths();
    let worker = CsepWorker::new(worker, &worker_hash, native, &native_hash).unwrap();
    let mut provisional_samples = 0;
    let stop = AtomicBool::new(false);
    let job = AnalogJob {
        run_id: 43,
        generation: 44,
        deck: "V1 in 0 PULSE(0 1 0 1e-9 1e-9 0.01 0.02)\nR1 in out 1000\nC1 out 0 1e-6\n",
        node: "out",
        sample_limit: 4_096,
        analysis: Analysis::Transient {
            step: 1.0e-6,
            stop: 1.0e-3,
        },
    };
    let result = worker.run_analog(job, Duration::from_secs(5), &stop, |samples| {
        provisional_samples += samples.len();
        stop.store(true, Ordering::Release);
        Ok(())
    });
    assert!(provisional_samples > 0);
    assert_eq!(result, Err(CsepError::Hardware(SimError::Cancelled)));
}

#[test]
#[ignore = "requires a hash-pinned NHSPICE CSEP worker and sibling native library"]
fn csep_analog_candidate_streams_a_real_operating_point() {
    let (worker, worker_hash, native, native_hash) = paths();
    assert!(matches!(
        CsepWorker::new(
            worker.clone(),
            &"0".repeat(64),
            native.clone(),
            &native_hash
        ),
        Err(SimError::BackendIdentityMismatch)
    ));
    assert!(matches!(
        CsepWorker::new(
            worker.clone(),
            &worker_hash,
            native.clone(),
            &"0".repeat(64)
        ),
        Err(SimError::BackendIdentityMismatch)
    ));
    let worker = CsepWorker::new(worker, &worker_hash, native, &native_hash).unwrap();
    let mut samples = Vec::new();
    let job = AnalogJob {
        run_id: 31,
        generation: 42,
        deck: DECK,
        node: "out",
        sample_limit: 16,
        analysis: Analysis::OperatingPoint,
    };
    let completion = worker
        .run_analog(
            job,
            Duration::from_secs(5),
            &AtomicBool::new(false),
            |chunk| {
                samples.extend_from_slice(chunk);
                Ok(())
            },
        )
        .unwrap();
    assert_eq!(completion.sample_count, 1);
    assert_eq!(samples.len(), 1);
    assert_eq!(samples[0].seconds, 0.0);
    assert!((samples[0].volts - 6.0).abs() < 1e-9);
}

#[test]
#[ignore = "requires the selected CSEP worker and sibling native library"]
fn selected_ac_job_finalizes_a_verified_scientific_capture() {
    use cirnet_contracts_native::capture::scientific::{self, Group};

    let (worker, worker_hash, native, native_hash) = paths();
    let worker = CsepWorker::new(worker, &worker_hash, native, &native_hash).unwrap();
    let channels = [
        Observation {
            kind: ObservationKind::Voltage,
            name: "out",
        },
        Observation {
            kind: ObservationKind::BranchCurrent,
            name: "V1",
        },
    ];
    let job = ChannelJob {
        run_id: 93,
        generation: 7,
        deck: "V1 in 0 0 AC 1\nR1 in out 1000\nC1 out 0 1e-7\n",
        channels: &channels,
        source: None,
        sample_limit: 256,
        analysis: Analysis::LinearAc {
            start: 1000.0,
            stop: 3000.0,
            points: 129,
        },
    };
    let artifact = worker
        .capture_channels(
            job,
            "ac-capture",
            Vec::new(),
            Duration::from_secs(5),
            &AtomicBool::new(false),
        )
        .unwrap();
    assert_eq!(artifact.descriptor.record_counts, [129]);
    let mut first_point = None;
    let mut chunks = 0;
    let header = scientific::inspect(artifact.output.as_slice(), &artifact.descriptor, |block| {
        chunks += 1;
        if chunks == 1 {
            let index = block.count as usize * 8;
            first_point = Some((
                f64::from_le_bytes(block.data[..8].try_into().unwrap()),
                f64::from_le_bytes(block.data[index..index + 8].try_into().unwrap()),
                f64::from_le_bytes(block.data[index + 8..index + 16].try_into().unwrap()),
            ));
        }
        Ok(())
    })
    .unwrap();
    let Group::Scientific { channels, .. } = &header.groups[0] else {
        panic!("expected scientific group")
    };
    assert_eq!(
        ["V", "A"],
        [channels[0].unit.as_str(), channels[1].unit.as_str()]
    );
    let (frequency, real, imag) = first_point.unwrap();
    assert_eq!(frequency, 1000.0);
    let omega_rc = std::f64::consts::TAU * frequency * 1e-4;
    assert!((real - 1.0 / (1.0 + omega_rc * omega_rc)).abs() < 1e-10);
    assert!((imag + omega_rc * real).abs() < 1e-10);
    assert!(chunks > 1);
    assert!(matches!(
        worker.capture_channels(
            job,
            "cancelled",
            Vec::new(),
            Duration::from_secs(5),
            &AtomicBool::new(true)
        ),
        Err(CsepError::Hardware(SimError::Cancelled))
    ));
}

#[test]
#[ignore = "requires a hash-pinned NHSPICE worker, native library and model package"]
fn selected_mixed_job_preserves_adaptive_rows_and_merges_native_event_channels() {
    use cirnet_contracts_native::capture::scientific::{self, Group};

    let worker = worker_with_models();
    let mut job = model_job(VOLTAGES, 94, 120e-9);
    job.event_names = &["x1.x1.dy", "x1.x2.dy"];
    let stop = AtomicBool::new(false);
    let spool = tempfile::tempdir().unwrap();
    let mut original_rows = Vec::new();
    let mut original_events = Vec::new();
    let completion = worker
        .run_models(
            job,
            Duration::from_secs(5),
            &stop,
            |chunk| {
                original_rows.extend(chunk.iter().map(|row| row.seconds.to_bits()));
                Ok(())
            },
            |chunk| {
                original_events.extend_from_slice(chunk);
                Ok(())
            },
        )
        .unwrap();
    original_events.sort_by(|a, b| {
        a.seconds
            .total_cmp(&b.seconds)
            .then(a.channel.cmp(&b.channel))
    });
    let artifact = worker
        .capture_models(
            job,
            "mixed-capture",
            Vec::new(),
            spool.path(),
            Duration::from_secs(5),
            &stop,
        )
        .unwrap();
    assert_eq!(
        artifact.descriptor.record_counts,
        [completion.sample_count, completion.event_count]
    );
    let mut exact_rows = Vec::new();
    let mut exact_events = Vec::new();
    let header = scientific::inspect(artifact.output.as_slice(), &artifact.descriptor, |block| {
        if block.group_id == 0 {
            exact_rows.extend(
                block.data[..block.count as usize * 8]
                    .as_chunks::<8>()
                    .0
                    .iter()
                    .map(|sample| u64::from_le_bytes(*sample)),
            );
        } else {
            for record in block.data.as_chunks::<12>().0 {
                exact_events.push(ModelEvent {
                    seconds: f64::from_le_bytes(record[..8].try_into().unwrap()),
                    channel: record[8],
                    state: record[10],
                    strength: record[11],
                });
            }
        }
        Ok(())
    })
    .unwrap();
    assert!(matches!(&header.groups[1], Group::Digital { signals, .. } if signals.len() == 2));
    assert_eq!(exact_rows, original_rows);
    assert_eq!(exact_events, original_events);
    assert!(
        exact_events
            .iter()
            .any(|event| event.seconds > 0.0 && ((event.seconds * 1e9).fract() > 0.0))
    );
}
