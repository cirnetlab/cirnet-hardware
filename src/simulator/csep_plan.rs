use super::{SimError, TrustedModelPackage};
use cirnet_contracts_native::{
    circuit_graph::{CircuitGraphV13, Provenance},
    wire_json,
};
use serde_json::Value;
use std::{collections::BTreeMap, fmt::Write};

const PACKAGE_ID: &str = "nhspice-educational";
const CATALOG_SHA256: &str = "88104d725c99feaa97377c2b088fc6ba71347ed9557e484ecb6202a030c19e6a";
const MAX_PACKAGES: usize = 16;
const HC08_SLOT: u8 = 1;
const PIN_NAMES: [&str; 14] = [
    "1", "2", "3", "4", "5", "6", "7", "8", "9", "10", "11", "12", "13", "14",
];
const OUTPUT_PINS: [&str; 4] = ["3", "6", "8", "11"];

pub(super) struct Plan {
    pub(super) deck: String,
    pub(super) placements: Vec<(u8, Vec<u16>)>,
    pub(super) events: BTreeMap<String, String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PinKind {
    Input,
    Output,
    Ground,
    Supply,
}

impl PinKind {
    fn from_pin(name: &str) -> Self {
        match name {
            "7" => Self::Ground,
            "14" => Self::Supply,
            name if OUTPUT_PINS.contains(&name) => Self::Output,
            _ => Self::Input,
        }
    }

    fn metadata(self) -> (&'static str, &'static str) {
        match self {
            Self::Input => ("input", "digital"),
            Self::Output => ("output", "digital"),
            Self::Ground => ("inout", "ground"),
            Self::Supply => ("inout", "power"),
        }
    }
}

struct Pin {
    kind: PinKind,
    node: Option<usize>,
}

#[derive(Default)]
struct Node {
    input: bool,
    output: bool,
    rail: Option<PinKind>,
    rail_set: bool,
    level: Option<bool>,
}

impl Node {
    fn add(&mut self, kind: PinKind) -> Result<(), SimError> {
        match kind {
            PinKind::Input => self.input = true,
            PinKind::Output if !self.output => self.output = true,
            PinKind::Ground | PinKind::Supply if self.rail.is_none_or(|rail| rail == kind) => {
                self.rail = Some(kind);
            }
            _ => return Err(SimError::UnsupportedGraphFeature),
        }
        Ok(())
    }

    fn drive(&mut self, kind: PinKind, level: bool) -> Result<(), SimError> {
        match kind {
            PinKind::Input => {}
            PinKind::Ground if !level => self.rail_set = true,
            PinKind::Supply if level => self.rail_set = true,
            _ => return Err(SimError::UnsupportedGraphFeature),
        }
        if self.level.is_some_and(|previous| previous != level) {
            return Err(SimError::UnsupportedGraphFeature);
        }
        self.level = Some(level);
        Ok(())
    }

    fn check(&self) -> Result<(), SimError> {
        if (self.rail.is_some() && !self.rail_set)
            || self.output && (self.level.is_some() || self.rail.is_some())
            || self.input && self.level.is_none() && !self.output
        {
            return Err(SimError::UnsupportedGraphFeature);
        }
        Ok(())
    }
}

fn presentation_properties(encoded: &str) -> bool {
    let Ok(Value::Object(properties)) = wire_json::parse_unique(encoded.as_bytes()) else {
        return false;
    };
    if properties.is_empty() {
        return true;
    }
    // Format projection wraps authored reference and extension metadata in this object.
    // Reject extensions until their effect on native execution is defined.
    properties.len() == 3
        && properties.get("reference").is_some_and(Value::is_string)
        && properties.get("extensions").is_some_and(|extensions| {
            extensions.is_null()
                || extensions
                    .as_object()
                    .is_some_and(serde_json::Map::is_empty)
        })
        && properties
            .get("placement_extensions")
            .and_then(Value::as_object)
            .is_some_and(serde_json::Map::is_empty)
}

pub(super) fn compile(value: &Value, models: &TrustedModelPackage) -> Result<Plan, SimError> {
    if value["instances"].as_array().is_some_and(|items| {
        items.len() > MAX_PACKAGES
            || items.iter().any(|item| {
                item["ports"]
                    .as_array()
                    .is_some_and(|ports| ports.len() > PIN_NAMES.len())
            })
    }) || value["nets"]
        .as_array()
        .is_some_and(|nets| nets.len() > MAX_PACKAGES * PIN_NAMES.len())
    {
        return Err(SimError::GraphLimit);
    }
    let graph = CircuitGraphV13::from_value(value.clone()).map_err(|_| SimError::Unexecutable)?;
    let Provenance::Native {
        resources,
        assembly_id: None,
        ..
    } = &graph.provenance
    else {
        return Err(SimError::UnsupportedGraphFeature);
    };
    if graph.instances.is_empty()
        || graph.physical.is_some()
        || graph.controls.iter().flatten().next().is_some()
        || graph.memory.iter().flatten().next().is_some()
        || graph.buses.iter().flatten().next().is_some()
    {
        return Err(SimError::UnsupportedGraphFeature);
    }
    if !resources.iter().any(|resource| {
        resource.kind == "library" && resource.id == PACKAGE_ID && resource.sha256 == CATALOG_SHA256
    }) {
        return Err(SimError::UnboundModel);
    }

    let mut instances: Vec<_> = graph.instances.iter().collect();
    instances.sort_by(|left, right| left.id.cmp(&right.id));
    let mut pins = BTreeMap::new();
    for instance in &instances {
        let identity = &instance.component;
        let model = models.resolve(identity)?;
        if identity.library.as_ref().is_none_or(|library| {
            library.id != PACKAGE_ID
                || library.version != "1.0.0"
                || library.sha256 != CATALOG_SHA256
        }) || identity.component_id.as_deref() != Some("hc08")
            || identity.revision.as_deref() != Some("1")
            || identity.variant.as_deref() != Some("educational")
            || model.native_subcircuit() != "EDU_HC08"
            || model.hardware_model() != Some("SN74HC08N")
            || model.ports().len() != PIN_NAMES.len()
        {
            return Err(SimError::UnboundModel);
        }
        if instance.ports.len() != PIN_NAMES.len()
            || instance.parameters.iter().flatten().next().is_some()
            || instance
                .properties_json
                .as_deref()
                .is_some_and(|properties| !presentation_properties(properties))
        {
            return Err(SimError::UnsupportedGraphFeature);
        }
        for port in &instance.ports {
            let name = port.id.as_str();
            let kind = PinKind::from_pin(name);
            let (direction, domain) = kind.metadata();
            if !PIN_NAMES.contains(&name)
                || model.ports().get(name).map(String::as_str) != Some(name)
                || port.width != Some(1)
                || port.direction.as_deref() != Some(direction)
                || port.domain.as_deref() != Some(domain)
            {
                return Err(SimError::UnsupportedGraphFeature);
            }
            pins.insert((instance.id.as_str(), name), Pin { kind, node: None });
        }
    }

    let mut nets: Vec<_> = graph.nets.iter().collect();
    nets.sort_by(|left, right| left.id.cmp(&right.id));
    let mut nodes = Vec::new();
    for net in nets {
        if net.directed_edges.iter().flatten().next().is_some() {
            return Err(SimError::UnsupportedGraphFeature);
        }
        if net.terminals.is_empty() {
            continue;
        }
        let mut node = Node::default();
        for terminal in &net.terminals {
            let pin = pins
                .get_mut(&(terminal.instance.as_str(), terminal.port.as_str()))
                .ok_or(SimError::Unexecutable)?;
            node.add(pin.kind)?;
            pin.node = Some(nodes.len());
        }
        let domain = match node.rail {
            Some(PinKind::Ground) => "ground",
            Some(PinKind::Supply) => "power",
            _ => "digital",
        };
        if net.domain.as_deref().is_some_and(|name| name != domain) {
            return Err(SimError::UnsupportedGraphFeature);
        }
        nodes.push(node);
    }
    for pin in pins.values_mut().filter(|pin| pin.node.is_none()) {
        let mut node = Node::default();
        node.add(pin.kind)?;
        pin.node = Some(nodes.len());
        nodes.push(node);
    }
    for setting in graph.inputs.iter().flatten() {
        let pin = &pins[&(setting.instance.as_str(), setting.id.as_str())];
        let level = match setting.value.as_str() {
            "0" => false,
            "1" => true,
            _ => return Err(SimError::UnsupportedGraphFeature),
        };
        nodes[pin.node.expect("assigned terminal")].drive(pin.kind, level)?;
    }

    let mut deck = String::new();
    let mut native_nodes = Vec::with_capacity(nodes.len());
    for (index, node) in nodes.iter().enumerate() {
        node.check()?;
        // Use generated names for every native node and source. Authored names stay in the alias map.
        let number = if node.rail == Some(PinKind::Ground) {
            0
        } else {
            index as u16 + 1
        };
        native_nodes.push(number);
        if let Some(level) = node.level
            && number != 0
        {
            let volts = if level { 5 } else { 0 };
            writeln!(deck, "V{number} n{number} 0 {volts}").unwrap();
        }
    }
    let mut placements = Vec::with_capacity(instances.len());
    let mut events = BTreeMap::new();
    for (index, instance) in instances.into_iter().enumerate() {
        let nodes = PIN_NAMES
            .iter()
            .map(|&pin| {
                let terminal = &pins[&(instance.id.as_str(), pin)];
                native_nodes[terminal.node.expect("assigned terminal")]
            })
            .collect();
        placements.push((HC08_SLOT, nodes));
        for (gate, pin) in OUTPUT_PINS.iter().enumerate() {
            events.insert(
                format!("{}.{}", instance.id, pin),
                format!("x{}.x{}.dy", index + 1, gate + 1),
            );
        }
    }
    Ok(Plan {
        deck,
        placements,
        events,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    #[ignore = "requires the separately checked out educational model package"]
    fn compiles_exact_powered_hc08_graph_and_rejects_unbound_topology() {
        let root = std::env::var_os("CIRNET_NHSPICE_MODEL_PACKAGE").unwrap();
        let models = TrustedModelPackage::load(
            std::path::Path::new(&root),
            CATALOG_SHA256,
            "5e0a62f2216612dd14c967c38a8674ca91814d6074f52422cd971ae10b818405",
        )
        .unwrap();
        let ports = |name| {
            let (direction, domain) = match name {
                "7" => ("inout", "ground"),
                "14" => ("inout", "power"),
                "3" | "6" | "8" | "11" => ("output", "digital"),
                _ => ("input", "digital"),
            };
            json!({"id":name,"direction":direction,"domain":domain,"width":1})
        };
        let component = json!({
            "library":{"id":"nhspice-educational","version":"1.0.0","sha256":CATALOG_SHA256},
            "component_id":"hc08","revision":"1","variant":"educational"
        });
        let mut graph = json!({
            "schema_version":"1.3", "circuit_id":"hc08",
            "provenance":{"kind":"native","project_id":"fixture","manifest_sha256":"0".repeat(64),
                "schematic_id":"schematic","resources":[
                    {"id":"schematic","kind":"schematic","sha256":"0".repeat(64)},
                    {"id":"nhspice-educational","kind":"library","sha256":CATALOG_SHA256}
                ]},
            "instances":[{"id":"u1","component":component,"ports":PIN_NAMES.map(ports)}],
            "nets":[{"id":"chain","domain":"digital","terminals":[{"instance":"u1","port":"3"},{"instance":"u1","port":"4"}]}],
            "inputs":(["1","2","5","7","9","10","12","13","14"].map(|pin| json!({
                "instance":"u1","id":pin,"value": if matches!(pin,"1"|"2"|"14") {"1"} else {"0"}
            }))),
        });
        let plan = compile(&graph, &models).unwrap();
        let (slot, pins) = &plan.placements[0];
        assert_eq!(*slot, 1);
        assert_eq!(pins.len(), 14);
        assert_eq!(pins[2], pins[3]);
        assert_eq!(pins[6], 0);
        assert!(
            plan.deck
                .contains(&format!("V{} n{} 0 5\n", pins[13], pins[13]))
        );
        assert!(!plan.deck.contains("u1"));
        assert_eq!(plan.events["u1.3"], "x1.x1.dy");
        assert_eq!(plan.events["u1.8"], "x1.x3.dy");

        let mut projected = graph.clone();
        projected["instances"][0]["properties_json"] =
            json!(r#"{"reference":"U1","extensions":null,"placement_extensions":{}}"#);
        let metadata_only = compile(&projected, &models).unwrap();
        assert_eq!(metadata_only.deck, plan.deck);
        assert_eq!(metadata_only.placements, plan.placements);
        assert_eq!(metadata_only.events, plan.events);
        for properties in [
            r#"{"reference":"U1","extensions":{"delay":1},"placement_extensions":{}}"#,
            r#"{"reference":"U1","extensions":null,"placement_extensions":{"main":{"drive":5}}}"#,
            r#"{"reference":"U1","voltage":9}"#,
        ] {
            projected["instances"][0]["properties_json"] = json!(properties);
            assert!(matches!(
                compile(&projected, &models),
                Err(SimError::UnsupportedGraphFeature)
            ));
        }

        let mut shared = graph.clone();
        let mut second = graph["instances"][0].clone();
        second["id"] = json!("u2");
        shared["instances"]
            .as_array_mut()
            .unwrap()
            .insert(0, second);
        let nets = shared["nets"].as_array_mut().unwrap();
        nets[0]["terminals"]
            .as_array_mut()
            .unwrap()
            .push(json!({"instance":"u2","port":"1"}));
        for (pin, domain) in [("7", "ground"), ("14", "power")] {
            nets.push(json!({"id":domain,"domain":domain,"terminals":[
                {"instance":"u1","port":pin},{"instance":"u2","port":pin}
            ]}));
        }
        shared["inputs"].as_array_mut().unwrap().extend(
            ["2", "4", "5", "9", "10", "12", "13"]
                .map(|pin| json!({"instance":"u2","id":pin,"value":"0"})),
        );
        let shared = compile(&shared, &models).unwrap();
        assert_eq!(shared.placements[0].1[2], shared.placements[1].1[0]);
        assert_eq!(shared.placements[0].1[13], shared.placements[1].1[13]);
        assert_eq!(shared.placements[1].1[6], 0);
        assert_eq!(shared.events["u2.3"], "x2.x1.dy");

        graph["inputs"].as_array_mut().unwrap().pop();
        assert!(matches!(
            compile(&graph, &models),
            Err(SimError::UnsupportedGraphFeature)
        ));
        graph["instances"][0]["component"]["revision"] = json!("wrong");
        assert!(matches!(
            compile(&graph, &models),
            Err(SimError::UnboundModel)
        ));
    }
}
