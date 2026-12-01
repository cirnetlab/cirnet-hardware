use cirnet_contracts_native::{capture, circuit_graph::migrate_legacy, validation::Registry};
use cirnet_hardware_native::simulator::{SimError, Simulator};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    path::PathBuf,
    sync::{Arc, atomic::AtomicBool},
};

fn simulator() -> Simulator {
    let root =
        PathBuf::from(std::env::var_os("CIRNET_CONTRACTS_ROOT").expect("pinned Contracts root"));
    let worker =
        PathBuf::from(std::env::var_os("CIRNET_SIM_CPP_WORKER").expect("pinned Simulator worker"));
    let sha256 = std::env::var("CIRNET_SIM_CPP_WORKER_SHA256").expect("pinned Simulator digest");
    let registry = Arc::new(Registry::load(&root).unwrap());
    Simulator::new(worker, &sha256, 4, &root, registry).unwrap()
}

#[test]
#[ignore = "requires the pinned Contracts resources and worker"]
fn worker_rejects_an_incorrect_sha256() {
    let root =
        PathBuf::from(std::env::var_os("CIRNET_CONTRACTS_ROOT").expect("pinned Contracts root"));
    let worker =
        PathBuf::from(std::env::var_os("CIRNET_SIM_CPP_WORKER").expect("pinned Simulator worker"));
    let mut digest =
        std::env::var("CIRNET_SIM_CPP_WORKER_SHA256").expect("pinned Simulator digest");
    let registry = Arc::new(Registry::load(&root).unwrap());
    let correct = Simulator::new(worker.clone(), &digest, 1, &root, registry.clone()).unwrap();
    correct.shutdown().unwrap();

    let replacement = if digest.starts_with('0') { "1" } else { "0" };
    digest.replace_range(..1, replacement);
    assert!(matches!(
        Simulator::new(worker, &digest, 1, &root, registry),
        Err(SimError::BackendUnavailable)
    ));
}

#[test]
#[ignore = "requires the pinned Contracts resources and worker"]
fn worker_preserves_digital_samples_and_exact_ncap() {
    let simulator = simulator();
    let graph = json!({
        "schema_version": "1.0", "circuit_id": "stage3-and",
        "modules": [
            {"id":"A", "type":"DIGITAL_SWITCH", "properties":{"state":false}},
            {"id":"B", "type":"DIGITAL_SWITCH", "properties":{"state":true}},
            {"id":"G", "type":"74HC08"},
        ],
        "connections": [
            {"source":"A.OUT", "destination":"G.A1"},
            {"source":"B.OUT", "destination":"G.B1"},
        ],
    });
    let plan = simulator.compile(&graph).unwrap();
    assert!(plan.has_endpoint("G.Y1"));
    let output = simulator
        .execute(
            &plan,
            &json!({"signals":["G.Y1"], "duration_ns":40}),
            &json!([{"time_ns":20,"inputs":{"A.OUT":1}}]),
            &Value::Null,
            &Value::Null,
            &AtomicBool::new(false),
        )
        .unwrap();
    let expected = json!([
        {"signal":"G.Y1","time_ns":0,"value":"X"},
        {"signal":"G.Y1","time_ns":8,"value":0},
        {"signal":"G.Y1","time_ns":28,"value":1},
    ]);
    assert_eq!(output["samples"], expected);
    let ncap = capture::encode_digital(&output["samples"], &output["duration_ns"]).unwrap();
    // The Stage 1 legacy reference fixture uses the same signal, times and levels.
    assert_eq!(
        format!("{:x}", Sha256::digest(ncap)),
        "a7d9fbe031939f9cdbf60f0f626b325beac173d9e720eb968fc62d9b83314010"
    );
    simulator.shutdown().unwrap();
}

fn canonical_and_graph() -> Value {
    let contracts = PathBuf::from(std::env::var_os("CIRNET_CONTRACTS_ROOT").unwrap());
    let registry = Registry::load(&contracts).unwrap();
    let original = json!({
        "schema_version": "1.0",
        "circuit_id": "canonical-and",
        "modules": [
            {"id":"SW1","type":"DIGITAL_SWITCH","properties":{"state":true}},
            {"id":"SW2","type":"DIGITAL_SWITCH","properties":{"state":true}},
            {"id":"U1","type":"74HC08","properties":{"delay_ns":6}},
            {"id":"LED1","type":"LED"}
        ],
        "connections": [
            {"source":"SW1.OUT","destination":"U1.A1"},
            {"source":"SW2.OUT","destination":"U1.B1"},
            {"source":"U1.Y1","destination":"LED1.IN"},
        ]
    });
    let original = serde_json::to_vec(&original).unwrap();
    let mut graph = migrate_legacy(&registry, &original).unwrap().graph;
    for net in &mut graph.nets {
        net.directed_edges = None;
        net.terminals.reverse();
    }
    let mut graph = serde_json::to_value(graph).unwrap();
    graph["inputs"] = json!([{"instance":"SW2","id":"OUT","value":"0"}]);
    graph
}

#[test]
#[ignore = "requires the pinned Contracts resources and worker"]
fn canonical_nets_drive_the_existing_worker_and_capture() {
    let simulator = simulator();
    let graph = canonical_and_graph();
    let plan = simulator.compile(&graph).unwrap();
    assert!(plan.has_endpoint("U1.Y1"));
    assert!(!plan.has_endpoint("U1.Y2"));
    let output = simulator
        .execute(
            &plan,
            &json!({"signals":["SW1.OUT","SW2.OUT","LED1.IN"],"duration_ns":100}),
            &json!([
                {"time_ns":20,"inputs":{"SW1.OUT":0}},
                {"time_ns":40,"inputs":{"SW2.OUT":1}},
                {"time_ns":60,"inputs":{"SW1.OUT":1}},
                {"time_ns":80,"inputs":{"SW2.OUT":0}}
            ]),
            &Value::Null,
            &Value::Null,
            &AtomicBool::new(false),
        )
        .unwrap();
    let samples = output["samples"].as_array().unwrap();
    assert!(samples.contains(&json!({"signal":"SW1.OUT","time_ns":0,"value":1})));
    assert!(samples.contains(&json!({"signal":"SW2.OUT","time_ns":0,"value":0})));
    let observed: Vec<_> = samples
        .iter()
        .filter(|row| row["signal"] == "LED1.IN")
        .cloned()
        .collect();
    assert_eq!(
        observed,
        json!([
            {"signal":"LED1.IN","time_ns":0,"value":"X"},
            {"signal":"LED1.IN","time_ns":6,"value":0},
            {"signal":"LED1.IN","time_ns":66,"value":1},
            {"signal":"LED1.IN","time_ns":86,"value":0},
        ])
        .as_array()
        .unwrap()
        .as_slice()
    );
    let capture = capture::encode_digital(&output["samples"], &output["duration_ns"]).unwrap();
    let decoded = capture::decode_digital(&capture).unwrap();
    assert_eq!(decoded["samples"], output["samples"]);
    simulator.shutdown().unwrap();
}

#[test]
#[ignore = "requires the pinned Contracts resources and worker"]
fn canonical_runtime_rejects_graphs_without_supported_bindings() {
    let simulator = simulator();
    let graph = canonical_and_graph();
    let mut dangling = graph.clone();
    dangling["nets"][0]["terminals"][0]["port"] = json!("missing");
    let mut wide = graph.clone();
    wide["instances"][0]["ports"][0]["width"] = json!(2);
    let mut analog = graph.clone();
    analog["nets"][0]["domain"] = json!("analog");
    let mut contention = graph.clone();
    for net in contention["nets"].as_array_mut().unwrap() {
        let terminals = net["terminals"].as_array_mut().unwrap();
        if terminals
            .iter()
            .any(|terminal| terminal["instance"] == "SW1")
        {
            terminals.push(json!({"instance":"SW2","port":"OUT"}));
        } else {
            terminals.retain(|terminal| terminal["instance"] != "SW2");
        }
    }
    assert!(matches!(
        simulator.preview(&graph),
        Err(SimError::Unexecutable)
    ));
    let mut unsupported = graph;
    unsupported["instances"][0]["component"]["type_id"] = json!("unmapped-switch");
    for invalid in [dangling, wide, analog, contention, unsupported] {
        assert!(matches!(
            simulator.compile(&invalid),
            Err(SimError::Unexecutable)
        ));
    }
    simulator.shutdown().unwrap();
}

#[test]
#[ignore = "requires the pinned Contracts resources and worker"]
fn native_physical_links_drive_the_existing_dc_series_model() {
    let bindings = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/rpc/fixtures/native-dc-model-bindings.json");
    let digest = format!("{:x}", Sha256::digest(std::fs::read(&bindings).unwrap()));
    let simulator = simulator()
        .with_native_model_bindings(&bindings, &digest)
        .unwrap();
    let library = json!({"id":"bench-library","version":"r1","sha256":"a".repeat(64)});
    let component = |id: &str| {
        json!({
            "library":library, "component_id":id,"revision":"r1","variant":"bench"
        })
    };
    let port = |id: &str, domain: &str| {
        json!({
            "id":id,"domain":domain,"direction":"inout","width":1
        })
    };
    let placement = |id: &str, schematic: Option<&str>| {
        let mut row =
            json!({"id":id,"translation_mm":[0,0,0],"rotation_xyzw":[0,0,0,1],"scale":[1,1,1]});
        if let Some(schematic) = schematic {
            row["schematic_instance"] = json!(schematic);
        }
        row
    };
    let terminal =
        |instance: &str, port: &str| json!({"kind":"port","instance":instance,"port":port});
    let contact = |id: &str| json!({"kind":"contact","board":"bench","contact":id});
    let mut graph = json!({
        "schema_version":"1.3","circuit_id":"native-dc",
        "provenance":{"kind":"native","project_id":"bench","manifest_sha256":"b".repeat(64),
            "schematic_id":"drawing","assembly_id":"layout","resources":[
                {"id":"bench-library","kind":"library","sha256":"a".repeat(64)},
                {"id":"drawing","kind":"schematic","sha256":"c".repeat(64)},
                {"id":"layout","kind":"assembly","sha256":"d".repeat(64)}
            ]},
        "instances":[
            {"id":"PS","component":component("supply"),"ports":[port("positive","power"),port("ground","ground")],
             "parameters":[{"id":"voltage","value":"5","unit":"volt"}]},
            {"id":"R","component":component("resistor"),"ports":[port("first","analog"),port("second","analog")],
             "parameters":[{"id":"resistance","value":"330","unit":"ohm"}]},
            {"id":"L","component":component("indicator"),"ports":[port("anode","analog"),port("cathode","analog")]}
        ],
        "nets":[],
        "physical":{
            "instances":[placement("bench",None),placement("power",Some("PS")),
                placement("series",Some("R")),placement("lamp",Some("L"))],
            "boards":[{"instance":"bench","id":"board","revision":"r1","contacts":[
                {"id":"A","node":"rail","position_mm":[0,0,0]},
                {"id":"B","node":"rail","position_mm":[1,0,0]}
            ]}],
            "mounts":[],
            "links":[
                {"id":"power-wire","start":terminal("power","positive"),"end":contact("A")},
                {"id":"feed-wire","start":contact("B"),"end":terminal("series","first")},
                {"id":"series-wire","start":terminal("series","second"),"end":terminal("lamp","anode")},
                {"id":"return-wire","start":terminal("lamp","cathode"),"end":terminal("power","ground")}
            ]
        }
    });
    let result = simulator.preview(&graph).unwrap();
    assert_eq!(result["device_states"]["PS"]["state"], "POWERED");
    assert_eq!(result["device_states"]["L"]["state"], "ON");
    assert_eq!(result["device_states"]["R"]["resistanceOhms"], 330);
    let legacy = json!({
        "schema_version":"1.1","circuit_id":"ref-dc",
        "modules":[{"id":"PS","type":"DC_SUPPLY","properties":{"voltage":5}},
            {"id":"R","type":"RESISTOR_AXIAL","properties":{"resistance_ohm":330}},
            {"id":"L","type":"LED_LTL307EE"}],
        "connections":[{"source":"PS.PLUS","destination":"R.A"},
            {"source":"R.B","destination":"L.A"},{"source":"L.K","destination":"PS.MINUS"}]
    });
    assert_eq!(
        result["device_states"],
        simulator.preview(&legacy).unwrap()["device_states"]
    );
    let physical = &mut graph["physical"];
    let resistor = &mut physical["instances"][2];
    resistor["parent"] = json!("bench");
    resistor["component"] = component("resistor");
    resistor["package"] = json!({"id":"axial","revision":"r1"});
    resistor["terminal_ports"] = json!([{"terminal":"wire-p1","port":"first"}]);
    physical["mounts"] = json!([{
        "instance":"series","board":"bench","mode":"rigid",
        "contacts":[{"terminal":"wire-p1","contact":"B"}]
    }]);
    physical["links"].as_array_mut().unwrap().remove(1);
    assert_eq!(
        simulator.preview(&graph).unwrap()["device_states"],
        result["device_states"]
    );
    let mut unresolved = graph.clone();
    unresolved["physical"]["mounts"][0]["contacts"][0]["terminal"] = json!("first");
    assert!(matches!(
        simulator.preview(&unresolved),
        Err(SimError::UnsupportedGraphFeature)
    ));
    // Hole coordinates are immaterial. Only a declared common node closes the circuit.
    graph["physical"]["boards"][0]["contacts"][1]
        .as_object_mut()
        .unwrap()
        .remove("node");
    assert_eq!(
        simulator.preview(&graph).unwrap()["device_states"]["L"]["state"],
        "OFF"
    );
    assert!(simulator.compile(&graph).is_ok());
    simulator.shutdown().unwrap();
}

#[test]
#[ignore = "requires the pinned Contracts resources and worker"]
fn preview_projects_powered_dc_and_reports_unsupported_parts() {
    let simulator = simulator();
    let graph = json!({
        "schema_version":"1.1", "circuit_id":"stage3-power",
        "modules":[
            {"id":"PS","type":"DC_SUPPLY","properties":{"voltage":5}},
            {"id":"U","type":"SN74HC08N"},
            {"id":"A","type":"DIGITAL_SWITCH","properties":{"state":true}},
            {"id":"R","type":"RESISTOR_AXIAL","properties":{"resistance_ohm":330}},
            {"id":"L","type":"LED_LTL307EE"},
        ],
        "connections":[
            {"source":"PS.PLUS","destination":"U.14"},
            {"source":"PS.MINUS","destination":"U.7"},
            {"source":"PS.PLUS","destination":"U.1"},
            {"source":"A.OUT","destination":"U.2"},
            {"source":"U.3","destination":"R.A"},
            {"source":"R.B","destination":"L.A"},
            {"source":"L.K","destination":"PS.MINUS"},
        ],
    });
    let output = simulator.preview(&graph).unwrap();
    assert_eq!(output["device_states"]["U"]["state"], "POWERED");
    assert_eq!(output["device_states"]["L"]["state"], "ON");
    assert_eq!(output["device_states"]["R"]["resistanceOhms"], 330);
    assert_eq!(output["pin_values"]["U.3"], 1);
    assert_eq!(output["diagnostics"], json!([]));
    let plan = simulator.compile(&graph).unwrap();
    let config = json!({"signals":["U.3", "U.1"], "duration_ns":30});
    let cancelled = AtomicBool::new(false);
    let capture = simulator
        .execute(
            &plan,
            &config,
            &Value::Null,
            &Value::Null,
            &Value::Null,
            &cancelled,
        )
        .unwrap();
    assert_eq!(
        capture["samples"],
        json!([
            {"signal":"U.3","time_ns":0,"value":"X"},
            {"signal":"U.1","time_ns":0,"value":1},
            {"signal":"U.3","time_ns":8,"value":1},
        ])
    );
    assert_eq!(capture["device_states"], output["device_states"]);
    assert_eq!(
        simulator.execute(
            &plan,
            &config,
            &Value::Null,
            &Value::Null,
            &json!({"PS.PLUS":0}),
            &cancelled
        ),
        Err(SimError::Unexecutable),
    );

    let unsupported = json!({
        "schema_version":"1.1", "circuit_id":"stage3-unsupported",
        "modules":[{"id":"Q","type":"TRANSISTOR_2N3904"}], "connections":[],
    });
    assert!(simulator.compile(&unsupported).is_err());
    assert_eq!(
        simulator.preview(&unsupported).unwrap()["device_states"]["Q"]["state"],
        "UNSUPPORTED"
    );
    simulator.shutdown().unwrap();
}

#[test]
#[ignore = "requires the pinned Contracts resources and worker"]
fn clock_and_vectors_preserve_order_and_exact_event_budget() {
    let simulator = simulator();
    let graph = json!({
        "schema_version":"1.0", "circuit_id":"clock",
        "modules":[{"id":"C","type":"CLOCK","properties":{"frequency_hz":100_000_000}}],
        "connections":[],
    });
    let plan = simulator.compile(&graph).unwrap();
    let clock = json!({"signal":"C.OUT","period_ns":5.0,"cycles":3.0});
    let config = json!({"signals":["C.OUT"],"duration_ns":12.0,"max_events":6.0});
    let cancelled = AtomicBool::new(false);
    let run = |config: &Value, vectors: &Value, cancelled: &AtomicBool| {
        simulator.execute(&plan, config, vectors, &clock, &Value::Null, cancelled)
    };
    let capture = run(&config, &Value::Null, &cancelled).unwrap();
    let timeline: Vec<_> = capture["samples"]
        .as_array()
        .unwrap()
        .iter()
        .map(|sample| sample["time_ns"].as_u64().unwrap())
        .collect();
    assert_eq!(timeline, [0, 2, 5, 7, 10, 12]);
    let mut too_few = config.clone();
    too_few["max_events"] = json!(5);
    assert_eq!(
        run(&too_few, &Value::Null, &cancelled),
        Err(SimError::EventLimit)
    );
    let vectors = json!([
        {"time_ns":2,"inputs":{"C.OUT":0}},
        {"time_ns":5,"inputs":{"C.OUT":1}},
    ]);
    let config = json!({"signals":["C.OUT"],"duration_ns":5});
    assert_eq!(
        run(&config, &vectors, &cancelled).unwrap()["samples"],
        json!([
            {"signal":"C.OUT","time_ns":0,"value":0},
            {"signal":"C.OUT","time_ns":5,"value":1},
        ]),
    );
    assert_eq!(
        run(&config, &vectors, &AtomicBool::new(true)),
        Err(SimError::Cancelled),
    );
    assert_eq!(
        simulator.preview(&graph).unwrap()["diagnostics"],
        json!([
            "Static DC preview holds clocks at their initial level; use virtual capture for waveforms."
        ]),
    );
    simulator.shutdown().unwrap();
    assert_eq!(
        run(&config, &vectors, &cancelled),
        Err(SimError::BackendUnavailable)
    );
}

#[test]
#[ignore = "requires the pinned Contracts resources and worker"]
fn mounted_breadboard_resolves_only_validated_bonds() {
    let root = PathBuf::from(std::env::var_os("CIRNET_CONTRACTS_ROOT").unwrap());
    let fixture =
        std::fs::read(root.join("contracts/design-models/fixtures/physical-mounting-parity.json"))
            .unwrap();
    let mut fixture = cirnet_contracts_native::wire_json::parse(&fixture).unwrap();
    let graph = &mut fixture["graph"];
    graph["modules"].as_array_mut().unwrap().push(json!({
        "id":"PS","type":"DC_SUPPLY","position":{"x":-5,"y":0,"z":5},
    }));
    graph["connections"] = json!([
        {"source":"PS.PLUS","destination":"BB.contact:rail:top-positive:01"},
        {"source":"BB.contact:rail:top-positive:50","destination":"BB.contact:terminal:A:25"},
        {"source":"PS.MINUS","destination":"BB.contact:terminal:J:31"},
        {"source":"PS.PLUS","destination":"BB.contact:terminal:J:25"},
        {"source":"PS.PLUS","destination":"BB.contact:terminal:J:26"},
    ]);
    let simulator = simulator();
    let preview = simulator.preview(graph).unwrap();
    assert_eq!(preview["device_states"]["U"]["state"], "POWERED");
    assert_eq!(preview["pin_values"]["U.3"], 1);
    // Existing physical mounting semantics reject a pin bonded to the wrong strip.
    graph["modules"][1]["mount"]["contacts"][0]["contactId"] = json!("terminal:F:26");
    assert!(matches!(
        simulator.compile(graph),
        Err(SimError::Unexecutable)
    ));
    assert_eq!(simulator.preview(graph), Err(SimError::Unexecutable));
    simulator.shutdown().unwrap();
}
