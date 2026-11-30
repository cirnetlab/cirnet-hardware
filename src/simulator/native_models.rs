use super::SimError;
use cirnet_contracts_native::{circuit_graph::ComponentIdentity, wire_json};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs::{self, File},
    io::Read,
    path::Path,
};

const MAX_BYTES: u64 = 256 * 1024;
const MAX_BINDINGS: usize = 256;
const MAX_PORTS: usize = 64;

#[derive(Default)]
pub(super) struct NativeModels(HashMap<Component, Model>);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Selection {
    version: u32,
    bindings: Vec<Binding>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Binding {
    component: Component,
    model: String,
    ports: BTreeMap<String, String>,
}

#[derive(Deserialize, Eq, Hash, PartialEq)]
#[serde(deny_unknown_fields)]
struct Component {
    library: Library,
    component_id: String,
    revision: String,
    variant: String,
}

#[derive(Deserialize, Eq, Hash, PartialEq)]
#[serde(deny_unknown_fields)]
struct Library {
    id: String,
    version: String,
    sha256: String,
}

pub(super) struct Model {
    pub(super) kind: String,
    pub(super) ports: BTreeMap<String, String>,
}

fn sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
}

fn identifier(value: &str) -> bool {
    (1..=128).contains(&value.len())
        && value.as_bytes()[0].is_ascii_alphanumeric()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte))
}

impl NativeModels {
    pub(super) fn load(path: &Path, digest: &str) -> Result<Self, String> {
        if !path.is_absolute() || !sha256(digest) {
            return Err(
                "Native model bindings require an absolute path and a lowercase SHA-256".into(),
            );
        }
        if !fs::metadata(path).is_ok_and(|metadata| metadata.is_file()) {
            return Err("Native model bindings must be a regular file".into());
        }
        let file = File::open(path)
            .map_err(|error| format!("Cannot open native model bindings: {error}"))?;
        let mut bytes = Vec::new();
        file.take(MAX_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|error| format!("Cannot read native model bindings: {error}"))?;
        if bytes.len() as u64 > MAX_BYTES || format!("{:x}", Sha256::digest(&bytes)) != digest {
            return Err(
                "Native model bindings exceed the byte limit or differ from the selected SHA-256"
                    .into(),
            );
        }
        let value = wire_json::parse_unique(&bytes)
            .map_err(|error| format!("Invalid native model bindings JSON: {error}"))?;
        let selection: Selection = serde_json::from_value(value)
            .map_err(|error| format!("Invalid native model bindings: {error}"))?;
        if selection.version != 1 || selection.bindings.len() > MAX_BINDINGS {
            return Err("Unsupported native model binding selection version or size".into());
        }
        let mut models = HashMap::with_capacity(selection.bindings.len());
        for Binding {
            component,
            model,
            ports,
        } in selection.bindings
        {
            if ![
                &component.library.id,
                &component.library.version,
                &component.component_id,
                &component.revision,
                &component.variant,
            ]
            .into_iter()
            .all(|id| identifier(id))
                || !sha256(&component.library.sha256)
                || ports.is_empty()
                || ports.len() > MAX_PORTS
                || ports.values().any(|id| !identifier(id) || id.contains('.'))
                || ports.values().collect::<HashSet<_>>().len() != ports.len()
            {
                return Err(
                    "Invalid native component identity or non-bijective model port bindings".into(),
                );
            }
            if models
                .insert(component, Model { kind: model, ports })
                .is_some()
            {
                return Err("Duplicate native component identity in model bindings".into());
            }
        }
        Ok(Self(models))
    }

    pub(super) fn models(&self) -> impl Iterator<Item = &Model> {
        self.0.values()
    }

    pub(super) fn resolve(&self, component: &ComponentIdentity) -> Result<&Model, SimError> {
        let library = component.library.as_ref().ok_or(SimError::UnboundModel)?;
        let (Some(component_id), Some(revision), Some(variant)) = (
            &component.component_id,
            &component.revision,
            &component.variant,
        ) else {
            return Err(SimError::UnboundModel);
        };
        let key = Component {
            library: Library {
                id: library.id.clone(),
                version: library.version.clone(),
                sha256: library.sha256.clone(),
            },
            component_id: component_id.clone(),
            revision: revision.clone(),
            variant: variant.clone(),
        };
        self.0.get(&key).ok_or(SimError::UnboundModel)
    }
}
