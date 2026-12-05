use cirnet_contracts_native::{capture, validation::Registry};
use cirnet_hardware_native::{
    pb::{self, ErrorCode},
    simulator::{
        Simulator,
        csep::{CsepWorker, ModelProfile},
    },
    station::{Operation, Outcome, StationHub},
};
use serde_json::{Value, json};
use std::{path::PathBuf, sync::Arc};

const CATALOG_PIN: &str = "88104d725c99feaa97377c2b088fc6ba71347ed9557e484ecb6202a030c19e6a";
const BINDINGS_PIN: &str = "5e0a62f2216612dd14c967c38a8674ca91814d6074f52422cd971ae10b818405";
const STATION: &str = "virtual-station-01";
const DURATION_NS: u64 = 200;

fn selected_path(name: &str) -> PathBuf {
    std::env::var_os(name)
        .unwrap_or_else(|| panic!("{name} is required for the selected CSEP candidate"))
        .into()
}

fn selected_digest(name: &str) -> String {
    std::env::var(name)
        .unwrap_or_else(|_| panic!("{name} is required for the selected CSEP candidate"))
}

fn selected_hub() -> (Arc<Simulator>, StationHub) {
    let contracts = selected_path("CIRNET_CONTRACTS_ROOT");
    let registry = Arc::new(Registry::load(&contracts).unwrap());
    let worker = CsepWorker::new(
        selected_path("CIRNET_NHSPICE_WORKER"),
        &selected_digest("CIRNET_NHSPICE_WORKER_SHA256"),
        selected_path("CIRNET_NHSPICE_NATIVE"),
        &selected_digest("CIRNET_NHSPICE_NATIVE_SHA256"),
    )
    .unwrap()
    .with_models(ModelProfile {
        root: selected_path("CIRNET_NHSPICE_MODELS"),
        catalog_sha256: CATALOG_PIN.into(),
        bindings_sha256: BINDINGS_PIN.into(),
        module: selected_path("CIRNET_NHSPICE_CODE_MODEL"),
        module_sha256: selected_digest("CIRNET_NHSPICE_CODE_MODEL_SHA256"),
        numerical: None,
    })
    .unwrap();
    let simulator = Arc::new(
        Simulator::new_csep_candidate(worker, 1, &contracts, Arc::clone(&registry)).unwrap(),
    );
    let hub = StationHub::new(Arc::clone(&simulator), registry, 1).unwrap();
    (simulator, hub)
}

fn hc08_graph() -> Value {
    let ports: Vec<_> = (1..=14)
        .map(|pin| {
            let (direction, domain) = match pin {
                3 | 6 | 8 | 11 => ("output", "digital"),
                7 => ("inout", "ground"),
                14 => ("inout", "power"),
                _ => ("input", "digital"),
            };
            json!({"id": pin.to_string(), "direction": direction, "domain": domain, "width": 1})
        })
        .collect();
    let inputs: Vec<_> = [1, 2, 4, 5, 7, 9, 10, 12, 13, 14]
        .into_iter()
        .map(|pin| {
            let value = if matches!(pin, 1 | 2 | 14) { "1" } else { "0" };
            json!({"instance": "u1", "id": pin.to_string(), "value": value})
        })
        .collect();
    json!({
        "schema_version": "1.3",
        "circuit_id": "hc08-csep-station",
        "provenance": {
            "kind": "native",
            "project_id": "csep-fixture",
            "manifest_sha256": "0".repeat(64),
            "schematic_id": "schematic",
            "resources": [
                {"id": "nhspice-educational", "kind": "library", "sha256": CATALOG_PIN},
                {"id": "schematic", "kind": "schematic", "sha256": "0".repeat(64)}
            ]
        },
        "instances": [{
            "id": "u1",
            "component": {
                "library": {"id": "nhspice-educational", "version": "1.0.0", "sha256": CATALOG_PIN},
                "component_id": "hc08",
                "revision": "1",
                "variant": "educational"
            },
            "ports": ports
        }],
        "inputs": inputs,
        "nets": []
    })
}

fn target(experiment_id: &str) -> pb::Target {
    pb::Target {
        station_id: STATION.into(),
        experiment_id: experiment_id.into(),
    }
}

async fn accept(hub: &StationHub, target: &pb::Target, operation: Operation) -> Outcome {
    let outcome = hub.execute(target.clone(), operation).await.unwrap();
    assert!(outcome.accepted, "{outcome:?}");
    assert_eq!(outcome.code, ErrorCode::Ok, "{outcome:?}");
    outcome
}

#[tokio::test]
#[ignore = "requires selected Contracts and hash-pinned NHSPICE worker, library and model package"]
async fn virtual_station_runs_hc08_and_returns_public_ncap() {
    let (simulator, hub) = selected_hub();
    let target = target("csep-hc08-run");
    let graph = hc08_graph();
    let preview = simulator.preview(&graph).unwrap();
    assert_eq!(
        preview["pin_values"],
        json!({"u1.3": 1, "u1.6": 0, "u1.8": 0, "u1.11": 0})
    );
    let samples = station_capture(&hub, target, graph, "u1.3").await;
    assert_eq!(
        samples,
        json!([{"signal":"gate-output","time_ns":0,"value":1}])
    );
    hub.shutdown().await.unwrap();
}

async fn station_capture(hub: &StationHub, target: pb::Target, graph: Value, probe: &str) -> Value {
    let capture_config = json!({"signals": ["gate-output"], "duration_ns": DURATION_NS});
    let plan = json!({
        "schema_version": "1.0",
        "station_id": STATION,
        "experiment_id": target.experiment_id,
        "endpoint_bindings": [{"endpoint_id": "gate-output", "node_id": probe, "role": "LOGIC_ANALYZER"}],
        "routing_allocations": [],
        "instrument_allocations": [{"endpoint_id": "gate-output", "instrument": "LOGIC_ANALYZER", "channel": 1}],
        "power_policy": {"profile_id": "virtual-1.0", "guarded": true},
        "capture_config": capture_config,
        "clock_config": {},
        "generator_config": [],
        "test_vectors": [],
        "runtime_safety_policy": {"profile_id": "virtual-1.0", "watchdog_required": true}
    });
    let decision = json!({"schema_version": "1.0", "decision": "RUN_NORMAL", "reasons": []});

    accept(hub, &target, Operation::EnterSafeState).await;
    let configured = accept(hub, &target, Operation::ConfigureCircuit(Ok(graph))).await;
    assert_eq!(configured.state, "READY");
    accept(hub, &target, Operation::Prepare { plan, decision }).await;
    accept(hub, &target, Operation::ApplyRouting).await;
    accept(hub, &target, Operation::GuardedPowerUp).await;
    let armed = accept(hub, &target, Operation::ArmCapture(capture_config)).await;
    assert_eq!(armed.state, "ARMED");

    let pending = hub
        .execute(target.clone(), Operation::ReadCapture)
        .await
        .unwrap();
    assert_eq!(pending.result["available"], false);
    assert!(pending.capture_payload.is_empty());

    accept(hub, &target, Operation::Start).await;
    let ready = accept(hub, &target, Operation::ReadCapture).await;
    assert_eq!(ready.result["available"], true);
    assert_eq!(ready.result["duration_ns"], DURATION_NS);
    assert!(!ready.capture_payload.is_empty());
    let ncap = capture::decode_digital(&ready.capture_payload).unwrap();
    assert_eq!(ncap["duration_ns"], DURATION_NS);
    assert_eq!(
        ready.result["sample_count"],
        ncap["samples"].as_array().unwrap().len()
    );
    accept(hub, &target, Operation::Stop).await;
    ncap["samples"].clone()
}

#[tokio::test]
#[ignore = "requires selected Contracts and hash-pinned NHSPICE worker, library and model package"]
async fn virtual_station_rejects_a_model_outside_the_trusted_catalog() {
    let (_simulator, hub) = selected_hub();
    let target = target("csep-unbound-model");
    let mut graph = hc08_graph();
    graph["instances"][0]["component"]["component_id"] = json!("unknown-model");
    let rejected = hub
        .execute(target.clone(), Operation::ConfigureCircuit(Ok(graph)))
        .await;
    match rejected {
        Ok(outcome) => {
            assert!(!outcome.accepted, "{outcome:?}");
            assert_eq!(outcome.code, ErrorCode::Unexecutable);
        }
        Err(code) => assert_eq!(code, ErrorCode::Unexecutable),
    }
    assert!(hub.execute(target.clone(), Operation::Start).await.is_err());
    let capture = hub.execute(target, Operation::ReadCapture).await.unwrap();
    assert_eq!(capture.result["available"], false);
    assert!(capture.capture_payload.is_empty());
    hub.shutdown().await.unwrap();
}

#[tokio::test]
#[ignore = "requires authored project projections and the selected NHSPICE package"]
async fn authored_hc08_preview_and_capture_measure_loaded_electrical_output() {
    let (simulator, hub) = selected_hub();
    let fixtures = selected_path("CIRNET_NHSPICE_AUTHORED_PROJECTS");
    for (variant, expected) in [
        ("powered", json!(1)),
        ("loaded", json!("X")),
        ("unpowered", json!("X")),
    ] {
        let graph: Value = serde_json::from_slice(
            &std::fs::read(fixtures.join(variant).join("graph.json")).unwrap(),
        )
        .unwrap();
        let id = graph["instances"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["component"]["component_id"] == "TI-SN74HC08N")
            .unwrap()["id"]
            .as_str()
            .unwrap();
        let probe = format!("{id}.3");
        let preview = simulator
            .preview(&graph)
            .unwrap_or_else(|error| panic!("{variant}: {error:?}"));
        assert_eq!(preview["pin_values"][&probe], expected, "{variant}");
        let samples = station_capture(&hub, target(variant), graph, &probe).await;
        assert_eq!(
            samples,
            json!([{"signal":"gate-output","time_ns":0,"value":expected}]),
            "{variant}"
        );
    }
    hub.shutdown().await.unwrap();
}
