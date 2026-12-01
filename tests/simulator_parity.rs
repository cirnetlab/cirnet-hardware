use cirnet_contracts_native::{capture, validation::Registry};
use cirnet_hardware_native::simulator::{SimError, Simulator};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    path::PathBuf,
    sync::{Arc, OnceLock, atomic::AtomicBool},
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

fn parity_simulator() -> Simulator {
    let bindings = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/rpc/fixtures/native-parity-model-bindings.json");
    let digest = format!("{:x}", Sha256::digest(std::fs::read(&bindings).unwrap()));
    simulator()
        .with_native_model_bindings(&bindings, &digest)
        .unwrap()
}

fn parity_instance(id: &str, component: &str) -> Value {
    static SIGNAL_CATALOG: OnceLock<Value> = OnceLock::new();
    let catalog = SIGNAL_CATALOG.get_or_init(|| {
        let root = PathBuf::from(std::env::var_os("CIRNET_CONTRACTS_ROOT").unwrap());
        let bytes =
            std::fs::read(root.join("contracts/design-models/signal-port-catalog.json")).unwrap();
        cirnet_contracts_native::wire_json::parse(&bytes).unwrap()
    });
    let bindings: Value = serde_json::from_str(include_str!(
        "rpc/fixtures/native-parity-model-bindings.json"
    ))
    .unwrap();
    let binding = bindings["bindings"]
        .as_array()
        .unwrap()
        .iter()
        .find(|binding| binding["component"]["component_id"] == component)
        .unwrap();
    let descriptor = catalog["components"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["type"] == binding["model"])
        .unwrap();
    let ports: Vec<_> = descriptor["ports"]
        .as_array()
        .unwrap()
        .iter()
        .map(|port| {
            json!({
                "id": binding["ports"][port["id"].as_str().unwrap()],
                "direction": port["direction"],
                "domain": port["domain"].as_str().unwrap().to_ascii_lowercase(), "width": 1,
            })
        })
        .collect();
    json!({"id":id, "component":binding["component"], "ports":ports})
}

fn native_graph(id: &str, instances: Vec<Value>, nets: Vec<Value>) -> Value {
    json!({
        "schema_version":"1.3","circuit_id":id,
        "provenance":{"kind":"native","project_id":"parity","manifest_sha256":"a".repeat(64),
            "schematic_id":"drawing","resources":[
                {"id":"parity-library","kind":"library","sha256":"b".repeat(64)},
                {"id":"drawing","kind":"schematic","sha256":"c".repeat(64)}
            ]},
        "instances":instances,"nets":nets
    })
}

fn native_assembly(graph: &mut Value, links: Vec<Value>) {
    graph["provenance"]["assembly_id"] = json!("layout");
    graph["provenance"]["resources"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id":"layout","kind":"assembly","sha256":"d".repeat(64)}));
    let placements: Vec<_> = graph["instances"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| {
            json!({"id":row["id"], "schematic_instance":row["id"],"translation_mm":[0,0,0],
                "rotation_xyzw":[0,0,0,1],"scale":[1,1,1]})
        })
        .collect();
    graph["physical"] = json!({"instances":placements, "boards":[], "mounts":[], "links":links});
}

fn link(id: &str, from: (&str, &str), to: (&str, &str)) -> Value {
    json!({"id":id, "start":{"kind":"port","instance":from.0,"port":from.1},
        "end":{"kind":"port","instance":to.0,"port":to.1}})
}

#[test]
#[ignore = "requires the pinned Contracts resources and worker"]
fn canonical_internal_switch_contacts_use_explicit_initial_control() {
    let simulator = parity_simulator();
    let mut graph = native_graph(
        "native-switch",
        vec![
            parity_instance("PS", "dc-supply"),
            parity_instance("R", "resistor"),
            parity_instance("L", "series-led"),
            parity_instance("S", "toggle"),
        ],
        vec![],
    );
    native_assembly(
        &mut graph,
        vec![
            link("feed", ("PS", "positive"), ("S", "common")),
            link("closed", ("S", "closed-when-set"), ("R", "first")),
            link("series", ("R", "second"), ("L", "anode")),
            link("return", ("L", "cathode"), ("PS", "ground")),
        ],
    );
    assert_eq!(
        simulator.preview(&graph).unwrap()["device_states"]["L"]["state"],
        "OFF"
    );
    graph["controls"] = json!([{"instance":"S","id":"state","value":"1"}]);
    let output = simulator.preview(&graph).unwrap();
    assert_eq!(output["device_states"]["S"]["state"], "PASSIVE");
    assert_eq!(output["device_states"]["L"]["state"], "ON");
    assert!(
        (output["device_states"]["L"]["currentAmps"]
            .as_f64()
            .unwrap()
            - 3.0 / 330.0)
            .abs()
            < 1e-12
    );
    assert!(simulator.compile(&graph).is_ok());
    graph["controls"][0]["id"] = json!("unknown");
    assert_eq!(
        simulator.preview(&graph),
        Err(SimError::UnsupportedGraphFeature)
    );
    simulator.shutdown().unwrap();
}

#[test]
#[ignore = "requires the pinned Contracts resources and worker"]
fn canonical_preview_only_part_does_not_become_executable() {
    let simulator = parity_simulator();
    let mut graph = native_graph(
        "native-unsupported",
        vec![parity_instance("Q", "transistor")],
        vec![],
    );
    native_assembly(&mut graph, vec![]);
    assert_eq!(
        simulator.preview(&graph).unwrap()["device_states"]["Q"]["state"],
        "UNSUPPORTED"
    );
    assert!(matches!(
        simulator.compile(&graph),
        Err(SimError::AnalogUnavailable)
    ));
    simulator.shutdown().unwrap();
}

#[test]
#[ignore = "requires the pinned Contracts resources and worker"]
fn canonical_dc_returns_use_the_bound_ground_port() {
    let simulator = parity_simulator();
    let mut graph = native_graph(
        "native-common-ground",
        vec![
            parity_instance("A", "dc-supply"),
            parity_instance("B", "dc-supply"),
        ],
        vec![],
    );
    let mut bonding = link("return", ("A", "ground"), ("B", "ground"));
    native_assembly(&mut graph, vec![bonding.clone()]);
    assert!(simulator.compile(&graph).is_ok());
    bonding["start"]["port"] = json!("positive");
    graph["physical"]["links"][0] = bonding;
    assert!(matches!(
        simulator.compile(&graph),
        Err(SimError::Unexecutable)
    ));
    simulator.shutdown().unwrap();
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
    let simulator = parity_simulator();
    let mut graph = native_graph(
        "stage3-and",
        vec![
            parity_instance("A", "source"),
            parity_instance("B", "source"),
            parity_instance("G", "gate"),
        ],
        vec![
            net("a", ("A", "OUT"), ("G", "A1")),
            net("b", ("B", "OUT"), ("G", "B1")),
        ],
    );
    graph["controls"] = json!([{"instance":"B", "id":"state", "value":"1"}]);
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

fn net(id: &str, from: (&str, &str), to: (&str, &str)) -> Value {
    json!({"id":id, "domain":"digital", "terminals":[
        {"instance":from.0,"port":from.1},{"instance":to.0,"port":to.1}
    ]})
}

fn canonical_and_graph() -> Value {
    let mut gate = parity_instance("U1", "gate");
    gate["parameters"] = json!([{"id":"delay","value":"6e-9","unit":"second"}]);
    let mut graph = native_graph(
        "canonical-and",
        vec![
            parity_instance("SW1", "source"),
            parity_instance("SW2", "source"),
            gate,
            parity_instance("LED1", "indicator"),
        ],
        vec![
            net("switch-one", ("U1", "A1"), ("SW1", "OUT")),
            net("switch-two", ("U1", "B1"), ("SW2", "OUT")),
            net("lamp", ("LED1", "IN"), ("U1", "Y1")),
        ],
    );
    graph["controls"] = json!([{"instance":"SW1","id":"state","value":"1"}]);
    graph
}

#[test]
#[ignore = "requires the pinned Contracts resources and worker"]
fn canonical_nets_drive_the_existing_worker_and_capture() {
    let simulator = parity_simulator();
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
    let simulator = parity_simulator();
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
    assert!(simulator.preview(&graph).is_ok());
    let mut unsupported = graph.clone();
    unsupported["instances"][0]["component"]["component_id"] = json!("unmapped-switch");
    assert!(matches!(
        simulator.compile(&unsupported),
        Err(SimError::UnboundModel)
    ));
    let mut unsupported = graph;
    unsupported["inputs"] = json!([{"instance":"SW2","id":"OUT","value":"0"}]);
    assert!(matches!(
        simulator.compile(&unsupported),
        Err(SimError::UnsupportedGraphFeature)
    ));
    for invalid in [dangling, wide, analog, contention] {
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
    let current = result["device_states"]["L"]["currentAmps"]
        .as_f64()
        .unwrap();
    assert!((current - 3.0 / 330.0).abs() < 1e-12);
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
fn canonical_powered_gate_drives_dc_and_exact_capture() {
    let simulator = parity_simulator();
    let mut graph = native_graph(
        "stage3-power",
        vec![
            parity_instance("PS", "dc-supply"),
            parity_instance("U", "hc08"),
            parity_instance("A", "source"),
            parity_instance("R", "resistor"),
            parity_instance("L", "series-led"),
        ],
        vec![],
    );
    graph["controls"] = json!([{"instance":"A", "id":"state", "value":"1"}]);
    native_assembly(
        &mut graph,
        vec![
            link("power", ("PS", "positive"), ("U", "14")),
            link("ground", ("PS", "ground"), ("U", "7")),
            link("signal-a", ("PS", "positive"), ("U", "1")),
            link("signal-b", ("A", "OUT"), ("U", "2")),
            link("gate", ("U", "3"), ("R", "first")),
            link("series", ("R", "second"), ("L", "anode")),
            link("return", ("L", "cathode"), ("PS", "ground")),
        ],
    );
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
            &json!({"PS.positive":0}),
            &cancelled
        ),
        Err(SimError::Unexecutable),
    );

    simulator.shutdown().unwrap();
}

#[test]
#[ignore = "requires the pinned Contracts resources and worker"]
fn canonical_rigid_mount_uses_exact_board_contacts_and_package_terminals() {
    let simulator = parity_simulator();
    let gate = parity_instance("U", "hc08");
    let component = gate["component"].clone();
    let mut graph = native_graph(
        "mounted-parity",
        vec![parity_instance("PS", "dc-supply"), gate],
        vec![],
    );
    let jumper = |contact: &str| json!({"board":"BB", "contact":contact});
    let wire = |id, port, hole| {
        json!({"id": id, "start": {"kind":"port","instance":"PS","port":port},
            "end":{"kind":"contact","board":"BB","contact":hole}})
    };
    native_assembly(
        &mut graph,
        vec![
            wire("power", "positive", "rail-1"),
            wire("ground", "ground", "ground"),
        ],
    );
    let physical = &mut graph["physical"];
    physical["instances"].as_array_mut().unwrap().push(json!({
        "id":"BB", "translation_mm":[0,0,0], "rotation_xyzw":[0,0,0,1], "scale":[1,1,1]
    }));
    let gate = &mut physical["instances"][1];
    gate["parent"] = json!("BB");
    gate["component"] = component;
    gate["package"] = json!({"id":"dip14","revision":"r1"});
    gate["terminal_ports"] = json!([
        {"terminal":"left-a","port":"1"}, {"terminal":"left-b","port":"2"},
        {"terminal":"ground-pin","port":"7"}, {"terminal":"power-pin","port":"14"}
    ]);
    physical["boards"] = json!([{"instance":"BB","id":"board","revision":"r1","contacts":[
        {"id":"rail-1","node":"rail","position_mm":[0,0,0]},
        {"id":"rail-2","node":"rail","position_mm":[1,0,0]},
        {"id":"bridge","node":"strip","position_mm":[0,0,1]},
        {"id":"supply","node":"rail","position_mm":[1,0,1]},
        {"id":"terminal-a","node":"strip","position_mm":[0,0,2]},
        {"id":"terminal-b","node":"strip","position_mm":[1,0,2]},
        {"id":"ground","position_mm":[0,0,3]},
        {"id":"unpowered","position_mm":[1,0,3]}
    ]}]);
    physical["jumpers"] = json!([{"id":"bridge","start":jumper("rail-2"),"end":jumper("bridge")}]);
    physical["mounts"] = json!([{"instance":"U","board":"BB","mode":"rigid","contacts":[
        {"terminal":"left-a","contact":"terminal-a"},
        {"terminal":"left-b","contact":"terminal-b"},
        {"terminal":"ground-pin","contact":"ground"},
        {"terminal":"power-pin","contact":"supply"}
    ]}]);
    let result = simulator.preview(&graph).unwrap();
    assert_eq!(result["device_states"]["U"]["state"], "POWERED");
    assert_eq!(result["pin_values"]["U.3"], 1);
    let mut disconnected = graph.clone();
    disconnected["physical"]["mounts"][0]["contacts"][3]["contact"] = json!("unpowered");
    assert_eq!(
        simulator.preview(&disconnected).unwrap()["device_states"]["U"]["state"],
        "UNPOWERED"
    );
    for invalid in ["missing-contact", "terminal-a"] {
        graph["physical"]["mounts"][0]["contacts"][3]["contact"] = json!(invalid);
        assert!(matches!(
            simulator.compile(&graph),
            Err(SimError::Unexecutable)
        ));
        assert_eq!(simulator.preview(&graph), Err(SimError::Unexecutable));
    }
    simulator.shutdown().unwrap();
}

#[test]
#[ignore = "requires the pinned Contracts resources and worker"]
fn clock_and_vectors_preserve_order_and_exact_event_budget() {
    let simulator = parity_simulator();
    let mut clock_part = parity_instance("C", "clock");
    clock_part["parameters"] = json!([{"id":"frequency","value":"1e8","unit":"hertz"}]);
    let graph = native_graph("clock", vec![clock_part], vec![]);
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
fn retired_circuit_graph_versions_are_rejected() {
    let simulator = parity_simulator();
    for version in ["1.0", "1.1", "1.2"] {
        let graph =
            json!({"schema_version":version,"circuit_id":"retired","modules":[],"connections":[]});
        assert!(matches!(
            simulator.compile(&graph),
            Err(SimError::Unexecutable)
        ));
        assert_eq!(simulator.preview(&graph), Err(SimError::Unexecutable));
    }
    simulator.shutdown().unwrap();
}
