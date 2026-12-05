use super::{SimError, TrustedModelPackage, native_models::TrustedModel};
use cirnet_contracts_native::{
    circuit_graph::{CircuitGraphV13, ComponentIdentity, Instance, LibraryRevision, Provenance},
    wire_json,
};
use serde_json::Value;
use std::{collections::BTreeMap, fmt::Write};

const PACKAGE_ID: &str = "nhspice-educational";
const CATALOG_SHA256: &str = "88104d725c99feaa97377c2b088fc6ba71347ed9557e484ecb6202a030c19e6a";
const MAX_PACKAGES: usize = 16;
const STANDARD_SHA256: &str = "08a5b3d77ad59fb80e7a26b2f185ea593529b43a3e83be52823a23edfbf99b0f";
const PIN_NAMES: [&str; 14] = [
    "1", "2", "3", "4", "5", "6", "7", "8", "9", "10", "11", "12", "13", "14",
];
const OUTPUT_PINS: [&str; 4] = ["3", "6", "8", "11"];

pub(super) struct Plan {
    pub(super) deck: String,
    pub(super) placements: Vec<(u8, Vec<u16>)>,
    pub(super) events: BTreeMap<String, String>,
    pub(super) electrical: BTreeMap<String, [u16; 2]>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PinKind {
    Input,
    Output,
    Ground,
    Supply,
    Passive,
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
            Self::Passive => ("inout", "analog"),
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
    source: bool,
    passive: bool,
    level: Option<bool>,
}

impl Node {
    fn add(&mut self, kind: PinKind) -> Result<(), SimError> {
        match kind {
            PinKind::Input => self.input = true,
            PinKind::Passive => self.passive = true,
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

    fn domain(&self, domain: &str) -> bool {
        match self.rail {
            Some(PinKind::Ground) => domain == "ground",
            Some(PinKind::Supply) => domain == "power",
            _ if self.passive => matches!(domain, "mixed" | "analog"),
            _ => domain == "digital",
        }
    }

    fn check(&self) -> Result<(), SimError> {
        if (self.rail.is_some() && !self.rail_set)
            || self.output && (self.level.is_some() || self.rail.is_some() || self.source)
            || self.input && self.level.is_none() && !self.output && !self.source && !self.passive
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

enum Device<'a> {
    Hc08(&'a TrustedModel, bool),
    Passive(&'a TrustedModel, &'static [&'static str]),
    Supply(f64),
}

impl Device<'_> {
    fn pin(&self, name: &str) -> Option<PinKind> {
        match self {
            Self::Hc08(_, _) if PIN_NAMES.contains(&name) => Some(PinKind::from_pin(name)),
            Self::Passive(_, pins) if pins.contains(&name) => Some(PinKind::Passive),
            Self::Supply(_) => match name {
                "PLUS" => Some(PinKind::Supply),
                "MINUS" => Some(PinKind::Ground),
                _ => None,
            },
            _ => None,
        }
    }

    fn pins(&self) -> &'static [&'static str] {
        match self {
            Self::Hc08(_, _) => &PIN_NAMES,
            Self::Passive(_, pins) => pins,
            Self::Supply(_) => &["PLUS", "MINUS"],
        }
    }
}

fn educational<'a>(
    models: &'a TrustedModelPackage,
    component: &str,
) -> Result<&'a TrustedModel, SimError> {
    models.resolve(&ComponentIdentity {
        type_id: None,
        library: Some(LibraryRevision {
            id: PACKAGE_ID.into(),
            version: "1.0.0".into(),
            sha256: CATALOG_SHA256.into(),
        }),
        component_id: Some(component.into()),
        revision: Some("1".into()),
        variant: Some("educational".into()),
    })
}

fn bind<'a>(instance: &Instance, models: &'a TrustedModelPackage) -> Result<Device<'a>, SimError> {
    let identity = &instance.component;
    let library = identity.library.as_ref().ok_or(SimError::UnboundModel)?;
    let component = identity
        .component_id
        .as_deref()
        .ok_or(SimError::UnboundModel)?;
    let revision = identity.revision.as_deref().ok_or(SimError::UnboundModel)?;
    let variant = identity.variant.as_deref().ok_or(SimError::UnboundModel)?;
    let standard = library.id == "cirnet-standard"
        && library.version == "r1"
        && library.sha256 == STANDARD_SHA256;
    let parameters = instance.parameters.as_deref().unwrap_or_default();

    if standard && variant == "standard" && (component, revision) == ("CIRNET-DC-SUPPLY", "r1") {
        let volts = match parameters {
            [] => 5.0,
            [parameter]
                if parameter.id == "voltage"
                    && parameter.unit == "volt"
                    && parameter.tolerance_ppm.unwrap_or_default() == 0 =>
            {
                parameter
                    .value
                    .parse::<f64>()
                    .ok()
                    .filter(|value| (0.0..=15.0).contains(value))
                    .ok_or(SimError::UnsupportedGraphFeature)?
            }
            _ => return Err(SimError::UnsupportedGraphFeature),
        };
        return Ok(Device::Supply(volts));
    }
    if !parameters.is_empty() {
        return Err(SimError::UnsupportedGraphFeature);
    }
    if standard && variant == "standard" {
        return match (component, revision) {
            ("TI-SN74HC08N", "r3") => Ok(Device::Hc08(educational(models, "hc08")?, true)),
            ("GENERIC-LED-5MM", "r3") => {
                Ok(Device::Passive(educational(models, "led")?, &["A", "K"]))
            }
            ("GENERIC-RESISTOR-AXIAL", "r7") => Ok(Device::Passive(
                educational(models, "resistor")?,
                &["A", "B"],
            )),
            ("GENERIC-CAPACITOR-CERAMIC", "r3") => Ok(Device::Passive(
                educational(models, "capacitor")?,
                &["A", "B"],
            )),
            _ => Err(SimError::UnboundModel),
        };
    }
    if library.id != PACKAGE_ID
        || library.version != "1.0.0"
        || library.sha256 != CATALOG_SHA256
        || revision != "1"
        || variant != "educational"
    {
        return Err(SimError::UnboundModel);
    }
    let model = models.resolve(identity)?;
    match component {
        "hc08" => Ok(Device::Hc08(model, false)),
        "led" => Ok(Device::Passive(model, &["A", "K"])),
        "resistor" | "capacitor" | "inductor" => Ok(Device::Passive(model, &["A", "B"])),
        _ => Err(SimError::UnboundModel),
    }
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
        || graph.memory.iter().flatten().next().is_some()
        || graph.buses.iter().flatten().next().is_some()
    {
        return Err(SimError::UnsupportedGraphFeature);
    }
    let mut instances: Vec<_> = graph.instances.iter().collect();
    instances.sort_by(|left, right| left.id.cmp(&right.id));
    let mut devices = BTreeMap::new();
    let mut pins = BTreeMap::new();
    for instance in &instances {
        let library = instance
            .component
            .library
            .as_ref()
            .ok_or(SimError::UnboundModel)?;
        if !resources.iter().any(|resource| {
            resource.kind == "library"
                && resource.id == library.id
                && resource.sha256 == library.sha256
        }) {
            return Err(SimError::UnboundModel);
        }
        let device = bind(instance, models)?;
        if instance.ports.len() != device.pins().len()
            || instance
                .properties_json
                .as_deref()
                .is_some_and(|properties| !presentation_properties(properties))
        {
            return Err(SimError::UnsupportedGraphFeature);
        }
        for port in &instance.ports {
            let name = port.id.as_str();
            let kind = device.pin(name).ok_or(SimError::UnsupportedGraphFeature)?;
            let (direction, domain) = kind.metadata();
            if port.width != Some(1)
                || port.direction.as_deref() != Some(direction)
                || port.domain.as_deref() != Some(domain)
            {
                return Err(SimError::UnsupportedGraphFeature);
            }
            pins.insert((instance.id.as_str(), name), Pin { kind, node: None });
        }
        devices.insert(instance.id.as_str(), device);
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
        if net
            .domain
            .as_deref()
            .is_some_and(|domain| !node.domain(domain))
        {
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

    let pin_node = |id, pin| pins[&(id, pin)].node.expect("assigned terminal");
    let mut controls = BTreeMap::new();
    for setting in graph.controls.iter().flatten() {
        let enabled = match setting.value.as_str() {
            "0" => false,
            "1" => true,
            _ => return Err(SimError::UnsupportedGraphFeature),
        };
        if setting.id != "state" || !matches!(devices[setting.instance.as_str()], Device::Supply(_))
        {
            return Err(SimError::UnsupportedGraphFeature);
        }
        controls.insert(setting.instance.as_str(), enabled);
    }
    let mut authored_return = None;
    let mut sources = Vec::new();
    for (&id, device) in &devices {
        let Device::Supply(volts) = device else {
            continue;
        };
        let plus = pin_node(id, "PLUS");
        let minus = pin_node(id, "MINUS");
        if nodes[plus].source
            || nodes[plus].level.is_some()
            || authored_return.is_some_and(|prior| prior != minus)
        {
            return Err(SimError::UnsupportedGraphFeature);
        }
        nodes[plus].source = true;
        nodes[plus].rail_set = true;
        nodes[minus].rail_set = true;
        authored_return = Some(minus);
        sources.push((plus, controls.get(id).copied().unwrap_or(true), volts));
    }
    for (&id, device) in &devices {
        if matches!(device, Device::Hc08(_, true))
            && (authored_return != Some(pin_node(id, "7")) || !nodes[pin_node(id, "14")].source)
        {
            return Err(SimError::UnsupportedGraphFeature);
        }
    }
    // The authored return is the sole reference within this qualified circuit.
    // Reject synthetic ground straps alongside it rather than short separate nets.
    if let Some(reference) = authored_return
        && nodes
            .iter()
            .enumerate()
            .any(|(index, node)| index != reference && node.rail == Some(PinKind::Ground))
    {
        return Err(SimError::UnsupportedGraphFeature);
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
    for (index, (plus, enabled, voltage)) in sources.into_iter().enumerate() {
        let number = native_nodes[plus];
        if enabled {
            writeln!(deck, "Vdc{} n{number} 0 {voltage}", index + 1).unwrap();
        } else {
            // Give a disconnected output a DC reference without driving the rail.
            writeln!(deck, "Rdc{} n{number} 0 1e12", index + 1).unwrap();
        }
    }
    let mut placements = Vec::with_capacity(instances.len());
    let mut events = BTreeMap::new();
    let mut electrical = BTreeMap::new();
    for (id, device) in devices {
        let model = match &device {
            Device::Hc08(model, _) | Device::Passive(model, _) => *model,
            Device::Supply(_) => continue,
        };
        let terminals = device.pins();
        if model.ports().len() != terminals.len()
            || terminals
                .iter()
                .any(|pin| !model.ports().contains_key(*pin))
        {
            return Err(SimError::UnboundModel);
        }
        let nodes: Vec<_> = terminals
            .iter()
            .map(|&pin| native_nodes[pin_node(id, pin)])
            .collect();
        placements.push((model.slot()?, nodes));
        if let Device::Hc08(_, authored) = device {
            for (gate, pin) in OUTPUT_PINS.iter().enumerate() {
                let alias = format!("{id}.{pin}");
                if authored {
                    electrical.insert(
                        alias.clone(),
                        [
                            native_nodes[pin_node(id, pin)],
                            native_nodes[pin_node(id, "14")],
                        ],
                    );
                }
                events.insert(alias, format!("x{}.x{}.dy", placements.len(), gate + 1));
            }
        }
    }
    Ok(Plan {
        deck,
        placements,
        events,
        electrical,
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

        let standard = "08a5b3d77ad59fb80e7a26b2f185ea593529b43a3e83be52823a23edfbf99b0f";
        let library = json!({"id":"cirnet-standard","version":"r1","sha256":standard});
        let mut authored = graph.clone();
        authored["provenance"]["resources"][1] =
            json!({"id":"cirnet-standard","kind":"library","sha256":standard});
        authored["instances"][0]["component"] = json!({
            "library":library,"component_id":"TI-SN74HC08N","revision":"r3","variant":"standard"
        });
        authored["instances"].as_array_mut().unwrap().push(json!({
            "id":"supply","component":{"library":library,"component_id":"CIRNET-DC-SUPPLY",
                "revision":"r1","variant":"standard"},
            "ports":[{"id":"PLUS","direction":"inout","domain":"power","width":1},
                     {"id":"MINUS","direction":"inout","domain":"ground","width":1}]
        }));
        authored["nets"].as_array_mut().unwrap().extend([
            json!({"id":"vdd","domain":"power","terminals":[
                {"instance":"u1","port":"14"},{"instance":"supply","port":"PLUS"}]}),
            json!({"id":"vss","domain":"ground","terminals":[
                {"instance":"u1","port":"7"},{"instance":"supply","port":"MINUS"}]}),
        ]);
        authored["inputs"]
            .as_array_mut()
            .unwrap()
            .retain(|setting| !matches!(setting["id"].as_str(), Some("7" | "14")));
        let powered = compile(&authored, &models).unwrap();
        assert_eq!(powered.placements.len(), 1);
        assert_eq!(powered.placements[0].1[6], 0);
        assert!(
            powered
                .deck
                .contains(&format!("Vdc1 n{} 0 5\n", powered.placements[0].1[13]))
        );
        authored["controls"] = json!([{"instance":"supply","id":"state","value":"0"}]);
        assert!(
            compile(&authored, &models)
                .unwrap()
                .deck
                .contains(" 0 1e12\n")
        );
        let wrong_pin = json!("1".repeat(64));
        authored["provenance"]["resources"][1]["sha256"] = wrong_pin.clone();
        authored["instances"][0]["component"]["library"]["sha256"] = wrong_pin.clone();
        authored["instances"][1]["component"]["library"]["sha256"] = wrong_pin;
        assert!(matches!(
            compile(&authored, &models),
            Err(SimError::UnboundModel)
        ));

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
