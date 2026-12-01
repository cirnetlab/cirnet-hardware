use super::{SimError, native_models::NativeModels, physical::Physical};
use cirnet_contracts_native::{
    circuit_graph::{
        CircuitGraphV13, Instance, Physical as PhysicalDesign, PhysicalEndpoint, Provenance,
    },
    wire_json,
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    path::Path,
};

const VISUAL: &[&str] = &[
    "BREADBOARD",
    "BREADBOARD_830",
    "BREADBOARD_630",
    "BREADBOARD_100",
    "BOARD",
    "POWER_SUPPLY",
    "GENERATOR",
    "OSCILLOSCOPE",
    "SIGNAL_MONITOR",
    "ANNOTATION",
    "LABEL",
];
const MAX_INSTANCES: usize = 2_000;
const MAX_CONNECTIONS: usize = 10_000;
const MAX_LOGICAL_PORTS: usize = 20_000;

pub(super) struct Catalog {
    parts: HashMap<String, Value>,
    signals: HashMap<String, Value>,
    native_models: NativeModels,
}

impl Catalog {
    pub(super) fn load(root: &Path) -> Result<Self, SimError> {
        let root = root
            .canonicalize()
            .map_err(|_| SimError::BackendUnavailable)?;
        let read = |file: &str| {
            let path = root
                .join("contracts/design-models")
                .join(file)
                .canonicalize()
                .map_err(|_| SimError::BackendUnavailable)?;
            if !path.starts_with(&root) {
                return Err(SimError::BackendUnavailable);
            }
            let bytes = fs::read(path).map_err(|_| SimError::BackendUnavailable)?;
            wire_json::parse(&bytes).map_err(|_| SimError::BackendUnavailable)
        };
        let by_type = |catalog: &Value, entries: &str, field: &str| {
            catalog[entries]
                .as_array()
                .ok_or(SimError::BackendUnavailable)?
                .iter()
                .map(|entry| {
                    let name = entry[field].as_str().ok_or(SimError::BackendUnavailable)?;
                    Ok((name.to_owned(), entry.clone()))
                })
                .collect::<Result<HashMap<_, _>, SimError>>()
        };
        let parts = by_type(&read("physical-parts.v1.json")?, "parts", "editorType")?;
        let signals = by_type(&read("signal-port-catalog.json")?, "components", "type")?;
        Ok(Self {
            parts,
            signals,
            native_models: NativeModels::default(),
        })
    }

    pub(super) fn load_native_models(&mut self, path: &Path, digest: &str) -> Result<(), String> {
        let selection = NativeModels::load(path, digest)?;
        for model in selection.models() {
            let descriptor = self
                .signals
                .get(&model.kind)
                .filter(|descriptor| match descriptor["execution"].as_str() {
                    Some("DIGITAL") => !self.parts.contains_key(&model.kind),
                    Some("DC_DIGITAL" | "UNAVAILABLE") => self.parts.contains_key(&model.kind),
                    _ => false,
                })
                .ok_or_else(|| {
                    format!("Native binding selects unsupported model {}", model.kind)
                })?;
            let ports = array(&descriptor["ports"]);
            let module = Module {
                id: "binding",
                kind: &model.kind,
                properties: &Value::Null,
                part: self.parts.get(&model.kind),
                model_ports: &model.ports,
            };
            let mut builder = Builder::default();
            builder
                .module(&module, false)
                .map_err(|_| format!("Native binding selects unsupported model {}", model.kind))?;
            if ports.len() != model.ports.len()
                || ports.iter().any(|port| {
                    !port["id"].as_str().is_some_and(|id| {
                        model.ports.contains_key(id)
                            && builder.ports.direction(&module.pin(id)).is_some()
                    })
                })
            {
                return Err(format!(
                    "Native binding must cover the model ports of {}",
                    model.kind
                ));
            }
        }
        self.native_models = selection;
        Ok(())
    }

    fn classify(&self, modules: &[Module<'_>]) -> Result<(), SimError> {
        let (mut unsupported, mut analog, mut mixed, mut digital) = (false, false, false, false);
        for module in modules {
            let descriptor = self
                .signals
                .get(module.kind)
                .ok_or(SimError::Unexecutable)?;
            match descriptor["execution"].as_str() {
                Some("VISUAL" | "DC_DIGITAL") => {}
                Some("DIGITAL") => digital = true,
                _ => {
                    unsupported = true;
                    for port in array(&descriptor["ports"]) {
                        match port["domain"].as_str() {
                            Some("ANALOG") => analog = true,
                            Some("MIXED") => mixed = true,
                            Some("DIGITAL" | "CLOCK") => digital = true,
                            _ => {}
                        }
                    }
                }
            }
        }
        if mixed || analog && digital {
            return Err(SimError::MixedSignalUnavailable);
        }
        if analog {
            return Err(SimError::AnalogUnavailable);
        }
        if unsupported {
            return Err(SimError::Unexecutable);
        }
        Ok(())
    }
}

pub(super) struct Module<'a> {
    pub(super) id: &'a str,
    pub(super) kind: &'a str,
    properties: &'a Value,
    pub(super) part: Option<&'a Value>,
    model_ports: &'a BTreeMap<String, String>,
}

impl Module<'_> {
    pub(super) fn property(&self, name: &str) -> Option<&Value> {
        self.properties.get(name)
    }

    pub(super) fn simulation(&self) -> &Value {
        self.part.map_or(&Value::Null, |part| &part["simulation"])
    }

    pub(super) fn model(&self) -> &str {
        self.simulation()["model"].as_str().unwrap_or("unavailable")
    }

    pub(super) fn number(&self, name: &str, setting: &str, default: f64) -> Result<f64, SimError> {
        let number = self
            .property(name)
            .or_else(|| self.simulation().get(setting))
            .map_or(Some(default), Value::as_f64);
        number
            .filter(|value| value.is_finite())
            .ok_or(SimError::Unexecutable)
    }

    pub(super) fn pin(&self, name: &str) -> String {
        let name = self.model_ports.get(name).map_or(name, String::as_str);
        format!("{}.{name}", self.id)
    }
}

pub(super) fn array(value: &Value) -> &[Value] {
    value.as_array().map(Vec::as_slice).unwrap_or_default()
}

pub(super) fn text(value: &Value) -> Result<&str, SimError> {
    value.as_str().ok_or(SimError::Unexecutable)
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Direction {
    Input,
    Output,
    Passive,
}

pub(super) struct Edge {
    pub(super) source: u32,
    pub(super) target: u32,
    pub(super) levels: [u8; 2],
}

pub(super) struct Gate {
    pub(super) operation: u8,
    pub(super) left: u32,
    pub(super) right: u32,
    pub(super) output: u32,
    pub(super) delay: u64,
    pub(super) enabled: bool,
}

pub(super) struct Clock {
    pub(super) name: String,
    pub(super) period: u64,
    pub(super) signal: u32,
}

pub(super) struct Plan {
    pub(super) endpoints: Vec<String>,
    pub(super) ids: HashMap<String, u32>,
    pub(super) edges: Vec<Edge>,
    pub(super) gates: Vec<Gate>,
    pub(super) sources: BTreeMap<String, u8>,
    pub(super) clocks: Vec<Clock>,
    pub(super) probes: Vec<String>,
    pub(super) physical: Option<Physical>,
}

struct Endpoint {
    name: String,
    direction: Direction,
}

#[derive(Default)]
struct Ports {
    endpoints: Vec<Endpoint>,
    ids: HashMap<String, u32>,
}

impl Ports {
    fn add(&mut self, name: String, direction: Direction) -> u32 {
        if let Some(&id) = self.ids.get(&name) {
            self.endpoints[id as usize].direction = direction;
            return id;
        }
        let id = self.endpoints.len() as u32;
        self.ids.insert(name.clone(), id);
        self.endpoints.push(Endpoint { name, direction });
        id
    }

    fn direction(&self, name: &str) -> Option<Direction> {
        self.ids
            .get(name)
            .map(|id| self.endpoints[*id as usize].direction)
    }

    fn get(&self, name: &str) -> Result<u32, SimError> {
        self.ids.get(name).copied().ok_or(SimError::Unexecutable)
    }
}

struct NamedGate {
    name: String,
    owner: String,
    gate: Gate,
}

#[derive(Default)]
struct Builder {
    ports: Ports,
    gates: Vec<NamedGate>,
    sources: BTreeMap<String, u8>,
    clocks: Vec<Clock>,
    probes: Vec<String>,
}

impl Builder {
    fn gate(
        &mut self,
        module: &Module<'_>,
        name: String,
        operation: u8,
        inputs: &[&str],
        output: &str,
        delay: u64,
    ) {
        let left = self.ports.add(module.pin(inputs[0]), Direction::Input);
        let right = if inputs.len() == 2 {
            self.ports.add(module.pin(inputs[1]), Direction::Input)
        } else {
            0
        };
        let output = self.ports.add(module.pin(output), Direction::Output);
        self.gates.push(NamedGate {
            name,
            owner: module.id.to_owned(),
            gate: Gate {
                operation,
                left,
                right,
                output,
                delay,
                enabled: true,
            },
        });
    }

    fn module(&mut self, module: &Module<'_>, preview: bool) -> Result<(), SimError> {
        let delay = match module.property("delay_ns") {
            Some(value) => value
                .as_u64()
                .filter(|delay| *delay <= 1_000_000_000)
                .ok_or(SimError::Unexecutable)?,
            None => 8,
        };
        let delay = if preview { 0 } else { delay };
        if let Some(part) = module.part {
            for pin in array(&part["package"]["pins"]) {
                self.ports
                    .add(module.pin(text(&pin["id"])?), Direction::Passive);
            }
            match module.model() {
                "dc-source" => {
                    let on = module
                        .property("power_on")
                        .map_or(Some(true), Value::as_bool)
                        .ok_or(SimError::Unexecutable)?;
                    if on {
                        let voltage = module.number("voltage", "defaultVoltage", 5.0)?;
                        for (name, value) in [("PLUS", u8::from(voltage > 0.0)), ("MINUS", 0)] {
                            let name = module.pin(name);
                            self.ports.add(name.clone(), Direction::Output);
                            self.sources.insert(name, value);
                        }
                    }
                }
                "hc08-powered" => {
                    for (index, gate) in array(&module.simulation()["gates"]).iter().enumerate() {
                        let inputs = gate["inputs"].as_array().ok_or(SimError::Unexecutable)?;
                        let [left, right] = inputs.as_slice() else {
                            return Err(SimError::Unexecutable);
                        };
                        self.gate(
                            module,
                            format!("{}:{}", module.id, index + 1),
                            0,
                            &[text(left)?, text(right)?],
                            text(&gate["output"])?,
                            delay,
                        );
                    }
                }
                _ => {}
            }
            return Ok(());
        }
        if VISUAL.contains(&module.kind) {
            return Ok(());
        }
        match module.kind {
            "DIGITAL_SWITCH" | "DIGITAL_INPUT" | "INPUT" => {
                let level = match module.property("value") {
                    Some(value) => value
                        .as_u64()
                        .filter(|value| *value <= 1)
                        .ok_or(SimError::Unexecutable)? as u8,
                    None => u8::from(
                        module
                            .property("state")
                            .map_or(Some(false), Value::as_bool)
                            .ok_or(SimError::Unexecutable)?,
                    ),
                };
                let name = module.pin("OUT");
                self.ports.add(name.clone(), Direction::Output);
                self.sources.insert(name, level);
            }
            "CLOCK" => {
                let frequency = module.number("frequency_hz", "unused", 1000.0)?;
                let period = (1_000_000_000.0 / frequency).round_ties_even();
                if frequency <= 0.0 || !period.is_finite() || period < 2.0 {
                    return Err(SimError::Unexecutable);
                }
                let name = module.pin("OUT");
                let signal = self.ports.add(name.clone(), Direction::Output);
                self.sources.insert(name.clone(), 0);
                self.clocks.push(Clock {
                    name,
                    period: period as u64,
                    signal,
                });
            }
            "LED" | "PROBE" | "OUTPUT" => {
                let name = module.pin("IN");
                self.ports.add(name.clone(), Direction::Input);
                self.probes.push(name);
            }
            "74HC08" => {
                for index in 1..=4 {
                    self.gate(
                        module,
                        format!("{}:{index}", module.id),
                        0,
                        &[&format!("A{index}"), &format!("B{index}")],
                        &format!("Y{index}"),
                        delay,
                    );
                }
            }
            "AND" => self.gate(module, module.id.into(), 0, &["A", "B"], "Y", delay),
            "OR" => self.gate(module, module.id.into(), 1, &["A", "B"], "Y", delay),
            "XOR" => self.gate(module, module.id.into(), 2, &["A", "B"], "Y", delay),
            "NOT" => self.gate(module, module.id.into(), 3, &["A"], "Y", delay),
            _ => return Err(SimError::Unexecutable),
        }
        Ok(())
    }
}

#[derive(Default)]
struct Nets {
    endpoints: HashMap<String, usize>,
    parent: Vec<usize>,
}

impl Nets {
    fn new_node(&mut self) -> usize {
        let index = self.parent.len();
        self.parent.push(index);
        index
    }

    fn root(&mut self, mut key: usize) -> usize {
        let mut root = key;
        while self.parent[root] != root {
            root = self.parent[root];
        }
        while self.parent[key] != key {
            let next = self.parent[key];
            self.parent[key] = root;
            key = next;
        }
        root
    }

    fn bond_nodes(&mut self, a: usize, b: usize) {
        let (a, b) = (self.root(a), self.root(b));
        if a != b {
            self.parent[a.max(b)] = a.min(b);
        }
    }

    fn groups(mut self) -> Vec<Vec<String>> {
        let mut groups: HashMap<_, Vec<_>> = HashMap::new();
        for (endpoint, key) in std::mem::take(&mut self.endpoints) {
            groups.entry(self.root(key)).or_default().push(endpoint);
        }
        let mut groups: Vec<_> = groups.into_values().collect();
        for group in &mut groups {
            group.sort();
        }
        groups.sort();
        groups
    }
}

pub(super) fn split_endpoint(value: &str) -> Result<(&str, &str), SimError> {
    value
        .split_once('.')
        .filter(|(_, pin)| !pin.contains('.'))
        .ok_or(SimError::Unexecutable)
}

fn part_connections(
    module: &Module<'_>,
    mut bond: impl FnMut(&str, &str) -> Result<(), SimError>,
) -> Result<(), SimError> {
    if let Some(part) = module.part {
        for internal in array(&part["internalConnections"]) {
            if let Some(when) = internal.get("when") {
                let key = text(&when["property"])?;
                let actual = module
                    .property(key)
                    .unwrap_or(&part["editor"]["defaults"][key]);
                let expected = &when["equals"];
                if actual != expected
                    && !matches!((actual.as_f64(), expected.as_f64()), (Some(a), Some(b)) if a == b)
                {
                    continue;
                }
            }
            let Some((first, rest)) = array(&internal["pins"]).split_first() else {
                return Err(SimError::Unexecutable);
            };
            let first = module.pin(text(first)?);
            for pin in rest {
                bond(&first, &module.pin(text(pin)?))?;
            }
        }
    }
    Ok(())
}

pub(super) fn compile(graph: &Value, catalog: &Catalog, preview: bool) -> Result<Plan, SimError> {
    let instances = graph["instances"]
        .as_array()
        .ok_or(SimError::Unexecutable)?;
    let nets = graph["nets"].as_array().ok_or(SimError::Unexecutable)?;
    if instances.len() > MAX_INSTANCES
        || nets.len() > MAX_CONNECTIONS
        || instances
            .iter()
            .flat_map(|instance| array(&instance["ports"]))
            .take(MAX_LOGICAL_PORTS + 1)
            .count()
            > MAX_LOGICAL_PORTS
    {
        return Err(SimError::GraphLimit);
    }
    let graph = CircuitGraphV13::from_value(graph.clone()).map_err(|_| SimError::Unexecutable)?;
    let Provenance::Native { resources, .. } = &graph.provenance else {
        return Err(SimError::Unexecutable);
    };
    let libraries: HashSet<_> = resources
        .iter()
        .filter(|resource| resource.kind == "library")
        .map(|resource| resource.id.as_str())
        .collect();
    let physical = graph.physical.as_ref();
    if graph.memory.iter().flatten().next().is_some() {
        return Err(SimError::UnsupportedGraphFeature);
    }

    let mut controls: HashMap<&str, Vec<(&str, &str)>> = HashMap::new();
    for setting in graph.controls.iter().flatten() {
        controls
            .entry(&setting.instance)
            .or_default()
            .push((&setting.id, &setting.value));
    }
    let mut builder = Builder::default();
    let mut declared = HashSet::new();
    let mut clock_ports = HashSet::new();
    let mut modules = Vec::with_capacity(graph.instances.len());
    let selections = graph
        .instances
        .iter()
        .map(|instance| {
            if instance
                .component
                .library
                .as_ref()
                .is_none_or(|library| !libraries.contains(library.id.as_str()))
            {
                return Err(SimError::UnboundModel);
            }
            let model = catalog.native_models.resolve(&instance.component)?;
            let settings = native_settings(
                instance,
                &model.kind,
                catalog.parts.get(&model.kind),
                controls
                    .get(instance.id.as_str())
                    .into_iter()
                    .flatten()
                    .copied(),
            )?;
            Ok((model, settings))
        })
        .collect::<Result<Vec<_>, SimError>>()?;
    for (instance, (model, settings)) in graph.instances.iter().zip(&selections) {
        let kind = model.kind.as_str();
        let descriptor = catalog.signals.get(kind).ok_or(SimError::Unexecutable)?;
        if instance.id.contains('.') {
            return Err(SimError::UnsupportedGraphFeature);
        }
        let part = catalog.parts.get(kind);
        let supported = match descriptor["execution"].as_str() {
            Some("DIGITAL" | "VISUAL") => part.is_none(),
            Some("DC_DIGITAL" | "UNAVAILABLE") => physical.is_some() && part.is_some(),
            _ => false,
        };
        if !supported {
            return Err(SimError::Unexecutable);
        }
        let module = Module {
            id: &instance.id,
            kind,
            properties: settings,
            part,
            model_ports: &model.ports,
        };
        builder.module(&module, preview)?;
        if model.ports.len() != instance.ports.len() {
            return Err(SimError::UnsupportedGraphFeature);
        }
        for port in &instance.ports {
            let endpoint = format!("{}.{}", instance.id, port.id);
            let modeled = array(&descriptor["ports"])
                .iter()
                .find(|modeled| {
                    modeled["id"]
                        .as_str()
                        .is_some_and(|id| module.pin(id) == endpoint)
                })
                .ok_or(SimError::Unexecutable)?;
            if builder.ports.direction(&endpoint).is_none()
                || port.width != Some(1)
                || port
                    .direction
                    .as_deref()
                    .is_none_or(|direction| modeled["direction"] != direction)
                || port.domain.as_deref().is_none_or(|domain| {
                    !modeled["domain"]
                        .as_str()
                        .is_some_and(|expected| expected.eq_ignore_ascii_case(domain))
                })
            {
                return Err(SimError::Unexecutable);
            }
            if modeled["domain"] == "CLOCK" {
                clock_ports.insert(endpoint.clone());
            }
            declared.insert(endpoint);
        }
        modules.push(module);
    }
    if !preview && physical.is_some() {
        catalog.classify(&modules)?;
    }
    let indexed: HashMap<_, _> = modules.iter().map(|module| (module.id, module)).collect();
    let groups = if let Some(physical) = physical {
        resolve_assembly(physical, &graph, &indexed, &builder.ports)?
    } else {
        resolve_logical(&graph, &clock_ports, &builder.ports)?
    };
    let connected_inputs: HashSet<_> = groups
        .iter()
        .filter(|group| group.len() > 1)
        .flatten()
        .map(String::as_str)
        .collect();
    for input in graph.inputs.iter().flatten() {
        let endpoint = format!("{}.{}", input.instance, input.id);
        let level = match input.value.as_str() {
            "0" => 0,
            "1" => 1,
            _ => return Err(SimError::UnsupportedGraphFeature),
        };
        if builder.ports.direction(&endpoint) != Some(Direction::Input)
            || connected_inputs.contains(endpoint.as_str())
        {
            return Err(SimError::UnsupportedGraphFeature);
        }
        builder.sources.insert(endpoint, level);
    }

    let physical = Physical::compile(&modules, &groups, &builder.ports.ids)?;
    let mut plan = finish_plan(builder, &groups, physical, &indexed)?;
    // A worker model can contain internal pins beyond those in the exchange.
    plan.ids.retain(|endpoint, _| declared.contains(endpoint));
    plan.sources
        .retain(|endpoint, _| declared.contains(endpoint));
    plan.clocks.retain(|clock| declared.contains(&clock.name));
    plan.probes.retain(|endpoint| declared.contains(endpoint));
    Ok(plan)
}

fn resolve_logical(
    graph: &CircuitGraphV13,
    clock_ports: &HashSet<String>,
    ports: &Ports,
) -> Result<Vec<Vec<String>>, SimError> {
    // Terminal membership is authoritative for a schematic with no assembly.
    let mut groups = Vec::with_capacity(graph.nets.len());
    for net in &graph.nets {
        if !matches!(net.domain.as_deref(), None | Some("digital" | "clock")) {
            return Err(SimError::Unexecutable);
        }
        let mut group: Vec<_> = net
            .terminals
            .iter()
            .map(|terminal| format!("{}.{}", terminal.instance, terminal.port))
            .collect();
        if group.iter().any(|endpoint| match net.domain.as_deref() {
            Some("digital") => clock_ports.contains(endpoint),
            Some("clock") => {
                ports.direction(endpoint) == Some(Direction::Output)
                    && !clock_ports.contains(endpoint)
            }
            _ => false,
        }) {
            return Err(SimError::UnsupportedGraphFeature);
        }
        group.sort();
        groups.push(group);
    }
    Ok(groups)
}

fn resolve_assembly(
    design: &PhysicalDesign,
    graph: &CircuitGraphV13,
    indexed: &HashMap<&str, &Module<'_>>,
    ports: &Ports,
) -> Result<Vec<Vec<String>>, SimError> {
    let jumpers = design.jumpers.as_deref().unwrap_or_default();
    let links = design.links.as_deref().unwrap_or_default();
    if design.instances.len() > MAX_INSTANCES
        || design
            .boards
            .iter()
            .map(|board| board.contacts.len())
            .sum::<usize>()
            > MAX_LOGICAL_PORTS
        || jumpers.len() + links.len() > MAX_CONNECTIONS
        || design
            .mounts
            .iter()
            .map(|mount| mount.contacts.len())
            .sum::<usize>()
            > MAX_CONNECTIONS
    {
        return Err(SimError::GraphLimit);
    }

    // An assembly is electrically independent of the reference schematic.
    // The schematic identifies modeled ports, while assembly bonds determine the nets.
    let mut placements = HashMap::new();
    let mut placed = HashSet::new();
    for placement in &design.instances {
        if let Some(instance) = placement.schematic_instance.as_deref() {
            if !placed.insert(instance) {
                return Err(SimError::UnsupportedGraphFeature);
            }
            placements.insert(placement.id.as_str(), (instance, placement));
        }
    }
    if placed.len() != indexed.len() {
        return Err(SimError::UnsupportedGraphFeature);
    }

    let mut nets = Nets::default();
    for name in ports.ids.keys() {
        let node = nets.new_node();
        nets.endpoints.insert(name.clone(), node);
    }
    for module in indexed.values() {
        part_connections(module, |a, b| {
            let a = *nets.endpoints.get(a).ok_or(SimError::Unexecutable)?;
            let b = *nets.endpoints.get(b).ok_or(SimError::Unexecutable)?;
            nets.bond_nodes(a, b);
            Ok(())
        })?;
    }
    let mut contacts = HashMap::new();
    for board in &design.boards {
        let mut board_nodes = HashMap::new();
        for contact in &board.contacts {
            let node = match &contact.node {
                Some(node) => *board_nodes.entry(node).or_insert_with(|| nets.new_node()),
                None => nets.new_node(),
            };
            contacts.insert((board.instance.as_str(), contact.id.as_str()), node);
        }
    }
    let contact = |board: &str, contact: &str| {
        contacts
            .get(&(board, contact))
            .copied()
            .ok_or(SimError::Unexecutable)
    };
    let logical: HashMap<_, _> = graph
        .instances
        .iter()
        .map(|instance| (instance.id.as_str(), &instance.component))
        .collect();
    let mut occupied = HashSet::new();
    for mount in &design.mounts {
        let &(instance, placement) = placements
            .get(mount.instance.as_str())
            .ok_or(SimError::UnsupportedGraphFeature)?;
        if placement.package.is_none() || placement.component.as_ref() != Some(logical[instance]) {
            return Err(SimError::UnsupportedGraphFeature);
        }
        let pins: HashMap<_, _> = placement
            .terminal_ports
            .iter()
            .flatten()
            .map(|binding| (binding.terminal.as_str(), binding.port.as_str()))
            .collect();
        for binding in &mount.contacts {
            if !occupied.insert((mount.board.as_str(), binding.contact.as_str())) {
                return Err(SimError::Unexecutable);
            }
            let port = pins
                .get(binding.terminal.as_str())
                .ok_or(SimError::UnsupportedGraphFeature)?;
            let term = nets
                .endpoints
                .get(&format!("{instance}.{port}"))
                .copied()
                .ok_or(SimError::UnsupportedGraphFeature)?;
            nets.bond_nodes(term, contact(&mount.board, &binding.contact)?);
        }
    }
    for wire in jumpers {
        nets.bond_nodes(
            contact(&wire.start.board, &wire.start.contact)?,
            contact(&wire.end.board, &wire.end.contact)?,
        );
    }
    let resolve = |endpoint: &PhysicalEndpoint, nets: &Nets| match endpoint {
        PhysicalEndpoint::Contact { board, contact: id } => contact(board, id),
        PhysicalEndpoint::Port { instance, port } => {
            let (authored, _) = placements
                .get(instance.as_str())
                .ok_or(SimError::Unexecutable)?;
            nets.endpoints
                .get(&format!("{authored}.{port}"))
                .copied()
                .ok_or(SimError::Unexecutable)
        }
    };
    for link in links {
        nets.bond_nodes(resolve(&link.start, &nets)?, resolve(&link.end, &nets)?);
    }
    let domains: HashMap<_, _> = graph
        .instances
        .iter()
        .flat_map(|instance| {
            let dc = indexed[instance.id.as_str()].part.is_some();
            instance.ports.iter().map(move |port| {
                (
                    format!("{}.{}", instance.id, port.id),
                    (port.domain.as_deref(), dc),
                )
            })
        })
        .collect();
    let groups = nets.groups();
    for group in groups.iter().filter(|group| group.len() > 1) {
        let mut non_dc = None;
        for endpoint in group {
            let Some(&(Some(domain), dc)) = domains.get(endpoint) else {
                return Err(SimError::Unexecutable);
            };
            if domain == "mixed" {
                return Err(SimError::MixedSignalUnavailable);
            }
            if !dc {
                let domain = if domain == "clock" { "digital" } else { domain };
                if non_dc
                    .replace(domain)
                    .is_some_and(|previous| previous != domain)
                {
                    return Err(SimError::Unexecutable);
                }
            }
        }
    }
    Ok(groups)
}

fn native_settings<'a>(
    instance: &Instance,
    kind: &str,
    part: Option<&Value>,
    controls: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> Result<Value, SimError> {
    let mut settings = json!({});
    for (control, value) in controls {
        let level = match value {
            "0" => false,
            "1" => true,
            _ => return Err(SimError::UnsupportedGraphFeature),
        };
        match (kind, control) {
            ("DC_SUPPLY", "state") => settings["power_on"] = json!(level),
            ("DIGITAL_SWITCH" | "DIGITAL_INPUT" | "INPUT", "state") => {
                settings["value"] = json!(u8::from(level))
            }
            _ if part.is_some_and(|part| {
                array(&part["internalConnections"])
                    .iter()
                    .any(|connection| {
                        connection["when"]["property"] == control
                            && connection["when"]["equals"].is_boolean()
                    })
            }) =>
            {
                settings[control] = json!(level)
            }
            _ => return Err(SimError::UnsupportedGraphFeature),
        }
    }
    for parameter in instance.parameters.iter().flatten() {
        if parameter.tolerance_ppm.unwrap_or_default() != 0 {
            return Err(SimError::UnsupportedGraphFeature);
        }
        match (kind, parameter.id.as_str(), parameter.unit.as_str()) {
            ("AND" | "OR" | "XOR" | "NOT" | "74HC08" | "SN74HC08N", "delay", "second") => {
                settings["delay_ns"] = json!(
                    exact_scaled_integer(&parameter.value, 9)
                        .filter(|delay| *delay <= 1_000_000_000)
                        .ok_or(SimError::UnsupportedGraphFeature)?
                );
            }
            ("CLOCK", "frequency", "hertz") => {
                settings["frequency_hz"] = json!(
                    exact_scaled_integer(&parameter.value, 0)
                        .filter(|frequency| (1..=500_000_000).contains(frequency))
                        .filter(|frequency| 1_000_000_000 % frequency == 0)
                        .ok_or(SimError::UnsupportedGraphFeature)?
                );
            }
            ("DC_SUPPLY", "voltage", "volt") => {
                settings["voltage"] = serde_json::from_str(&parameter.value)
                    .map_err(|_| SimError::UnsupportedGraphFeature)?;
            }
            ("RESISTOR_AXIAL", "resistance", "ohm") => {
                settings["resistanceOhms"] = serde_json::from_str(&parameter.value)
                    .map_err(|_| SimError::UnsupportedGraphFeature)?;
            }
            ("GENERIC_LED", "forward-voltage", "volt") => {
                settings["forwardVoltageVolts"] = serde_json::from_str(&parameter.value)
                    .map_err(|_| SimError::UnsupportedGraphFeature)?;
            }
            ("GENERIC_LED", "maximum-current", "ampere") => {
                settings["maxCurrentAmps"] = serde_json::from_str(&parameter.value)
                    .map_err(|_| SimError::UnsupportedGraphFeature)?;
            }
            _ => return Err(SimError::UnsupportedGraphFeature),
        }
    }
    Ok(settings)
}

// Model timing accepts only exact, nonnegative integral hertz or nanoseconds.
fn exact_scaled_integer(value: &str, scale: i32) -> Option<u64> {
    let (mantissa, exponent) = match value.split_once(['e', 'E']) {
        Some((mantissa, exponent)) => (mantissa, exponent.parse::<i32>().ok()?),
        None => (value, 0),
    };
    let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    if whole.is_empty()
        || !whole
            .bytes()
            .chain(fraction.bytes())
            .all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    let digits = format!("{whole}{fraction}");
    let significant = digits.trim_start_matches('0');
    if significant.is_empty() {
        return Some(0);
    }
    let power = scale
        .checked_add(exponent)?
        .checked_sub(i32::try_from(fraction.len()).ok()?)?;
    if power < 0 {
        let split = significant
            .len()
            .checked_sub(usize::try_from(power.unsigned_abs()).ok()?)?;
        let (integer, remainder) = significant.split_at(split);
        return remainder
            .bytes()
            .all(|byte| byte == b'0')
            .then(|| integer.parse().ok())
            .flatten();
    }
    significant
        .parse::<u64>()
        .ok()?
        .checked_mul(10u64.checked_pow(power.unsigned_abs())?)
}

fn finish_plan(
    mut builder: Builder,
    groups: &[Vec<String>],
    physical: Option<Physical>,
    indexed: &HashMap<&str, &Module<'_>>,
) -> Result<Plan, SimError> {
    if let Some(physical) = &physical {
        for gate in &mut builder.gates {
            if indexed[gate.owner.as_str()].model() == "hc08-powered" {
                gate.gate.enabled = physical.powered(&gate.owner);
            }
        }
    }
    let mut nets = Vec::new();
    for group in groups {
        let drivers: Vec<_> = group
            .iter()
            .filter(|name| builder.ports.direction(name) == Some(Direction::Output))
            .collect();
        if drivers.len() > 1
            && !drivers.iter().all(|name| {
                split_endpoint(name).is_ok_and(|(module, _)| {
                    indexed.get(module).is_some_and(|module| {
                        module.model() == "dc-source" && module.pin("MINUS") == name.as_str()
                    })
                })
            })
        {
            return Err(SimError::Unexecutable);
        }
        if let Some(source) = drivers.first() {
            for target in group
                .iter()
                .filter(|name| builder.ports.direction(name) == Some(Direction::Input))
            {
                let levels = match &physical {
                    Some(physical) => physical.levels(indexed, source, target)?,
                    None => [0, 1],
                };
                nets.push((
                    source.as_str(),
                    target.as_str(),
                    Edge {
                        source: builder.ports.get(source)?,
                        target: builder.ports.get(target)?,
                        levels,
                    },
                ));
            }
        }
    }
    nets.sort_by_key(|(source, target, _)| (*source, *target));
    builder.gates.sort_by(|a, b| a.name.cmp(&b.name));
    builder.probes.sort();
    Ok(Plan {
        endpoints: builder
            .ports
            .endpoints
            .into_iter()
            .map(|endpoint| endpoint.name)
            .collect(),
        ids: builder.ports.ids,
        edges: nets.into_iter().map(|(_, _, edge)| edge).collect(),
        gates: builder.gates.into_iter().map(|named| named.gate).collect(),
        sources: builder.sources,
        clocks: builder.clocks,
        probes: builder.probes,
        physical,
    })
}
