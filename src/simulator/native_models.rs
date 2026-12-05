use super::SimError;
use cirnet_contracts_native::{circuit_graph::ComponentIdentity, wire_json};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs::{self, File},
    io::Read,
    path::{Path, PathBuf},
};

const MAX_BYTES: u64 = 256 * 1024;
const MAX_BINDINGS: usize = 256;
const MAX_PORTS: usize = 64;
const MAX_MODEL_BYTES: u64 = 64 * 1024;
const MAX_PACKAGE_MODEL_BYTES: usize = 1024 * 1024;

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

/// Verified catalog and immutable model sources for the NHSPICE candidate.
pub struct TrustedModelPackage(HashMap<Component, TrustedModel>);

/// A model selected using the full component and library identity.
pub struct TrustedModel {
    slot: usize,
    native_subcircuit: String,
    hardware_model: Option<String>,
    ports: BTreeMap<String, String>,
    source: Vec<u8>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PackageCatalog {
    schema_version: u32,
    library: CatalogLibrary,
    models: Vec<CatalogModel>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CatalogLibrary {
    id: String,
    version: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CatalogModel {
    component_id: String,
    revision: String,
    variant: String,
    native_subcircuit: String,
    resource: String,
    sha256: String,
    ports: BTreeMap<String, String>,
    hardware_model: Option<String>,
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

fn valid_ports(ports: &BTreeMap<String, String>) -> bool {
    !ports.is_empty()
        && ports.len() <= MAX_PORTS
        && ports.values().all(|id| identifier(id) && !id.contains('.'))
        && ports.values().collect::<HashSet<_>>().len() == ports.len()
}

fn read_verified(path: &Path, digest: &str, limit: u64, label: &str) -> Result<Vec<u8>, String> {
    if !fs::metadata(path).is_ok_and(|metadata| metadata.is_file()) {
        return Err(format!("{label} must be a regular file"));
    }
    let file = File::open(path).map_err(|error| format!("Cannot open {label}: {error}"))?;
    if !file.metadata().is_ok_and(|metadata| metadata.is_file()) {
        return Err(format!("{label} must be a regular file"));
    }
    let mut bytes = Vec::new();
    file.take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("Cannot read {label}: {error}"))?;
    if bytes.len() as u64 > limit {
        return Err(format!("{label} exceeds the byte limit"));
    }
    if format!("{:x}", Sha256::digest(&bytes)) != digest {
        return Err(format!("{label} bytes differ from the selected SHA-256"));
    }
    Ok(bytes)
}

fn is_link(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    {
        metadata.file_type().is_symlink()
    }
}

fn package_file(root: &Path, relative: &str) -> Result<PathBuf, String> {
    let mut path = root.to_path_buf();
    let mut segments = relative.split('/').peekable();
    while let Some(segment) = segments.next() {
        if !identifier(segment) || segment.ends_with('.') {
            return Err("Invalid trusted model package resource path".into());
        }
        path.push(segment);
        let metadata = fs::symlink_metadata(&path)
            .map_err(|error| format!("Cannot inspect trusted model package resource: {error}"))?;
        let expected_type = if segments.peek().is_some() {
            metadata.is_dir()
        } else {
            metadata.is_file()
        };
        if !expected_type || is_link(&metadata) {
            return Err("Invalid trusted model package resource file type".into());
        }
    }
    Ok(path)
}

impl Component {
    fn from_identity(component: &ComponentIdentity) -> Result<Self, SimError> {
        let library = component.library.as_ref().ok_or(SimError::UnboundModel)?;
        let (Some(component_id), Some(revision), Some(variant)) = (
            &component.component_id,
            &component.revision,
            &component.variant,
        ) else {
            return Err(SimError::UnboundModel);
        };
        Ok(Self {
            library: Library {
                id: library.id.clone(),
                version: library.version.clone(),
                sha256: library.sha256.clone(),
            },
            component_id: component_id.clone(),
            revision: revision.clone(),
            variant: variant.clone(),
        })
    }
}

impl NativeModels {
    pub(super) fn load(path: &Path, digest: &str) -> Result<Self, String> {
        if !path.is_absolute() || !sha256(digest) {
            return Err(
                "Native model bindings require an absolute path and a lowercase SHA-256".into(),
            );
        }
        let bytes = read_verified(path, digest, MAX_BYTES, "Native model bindings")?;
        Self::from_bytes(&bytes)
    }

    fn from_bytes(bytes: &[u8]) -> Result<Self, String> {
        let value = wire_json::parse_unique(bytes)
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
                || !valid_ports(&ports)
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
        let key = Component::from_identity(component)?;
        self.0.get(&key).ok_or(SimError::UnboundModel)
    }
}

impl TrustedModelPackage {
    /// Loads a package using independently approved digests for the catalog and bindings.
    pub fn load(root: &Path, catalog_sha256: &str, bindings_sha256: &str) -> Result<Self, String> {
        if !root.is_absolute() || !sha256(catalog_sha256) || !sha256(bindings_sha256) {
            return Err(
                "Trusted model package requires an absolute directory and lowercase SHA-256 pins"
                    .into(),
            );
        }
        if !fs::symlink_metadata(root)
            .is_ok_and(|metadata| metadata.is_dir() && !is_link(&metadata))
        {
            return Err("Trusted model package must be a regular directory".into());
        }
        let catalog_path = package_file(root, "catalog.json")?;
        let bytes = read_verified(
            &catalog_path,
            catalog_sha256,
            MAX_BYTES,
            "Trusted model catalog",
        )?;
        let value = wire_json::parse_unique(&bytes)
            .map_err(|error| format!("Invalid trusted model catalog JSON: {error}"))?;
        let catalog: PackageCatalog = serde_json::from_value(value)
            .map_err(|error| format!("Invalid trusted model catalog: {error}"))?;
        if catalog.schema_version != 1
            || catalog.models.is_empty()
            || catalog.models.len() > MAX_BINDINGS
            || !identifier(&catalog.library.id)
            || !identifier(&catalog.library.version)
        {
            return Err("Invalid trusted model catalog version, library, or model count".into());
        }

        let bindings_path = package_file(root, "bindings.json")?;
        let mut bindings = NativeModels::load(&bindings_path, bindings_sha256)?.0;
        let mut models = HashMap::with_capacity(catalog.models.len());
        let mut model_bytes = 0;
        for (index, entry) in catalog.models.into_iter().enumerate() {
            if !identifier(&entry.component_id)
                || !identifier(&entry.revision)
                || !identifier(&entry.variant)
                || !identifier(&entry.native_subcircuit)
                || !entry
                    .native_subcircuit
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
                || !sha256(&entry.sha256)
                || !valid_ports(&entry.ports)
                || !entry.ports.keys().all(|id| identifier(id))
                || entry
                    .hardware_model
                    .as_deref()
                    .is_some_and(|id| !identifier(id))
            {
                return Err("Invalid trusted model catalog entry".into());
            }
            let key = Component {
                library: Library {
                    id: catalog.library.id.clone(),
                    version: catalog.library.version.clone(),
                    sha256: catalog_sha256.into(),
                },
                component_id: entry.component_id,
                revision: entry.revision,
                variant: entry.variant,
            };
            match (&entry.hardware_model, bindings.remove(&key)) {
                (None, None) => {}
                (Some(kind), Some(binding))
                    if *kind == binding.kind && entry.ports == binding.ports => {}
                _ => {
                    return Err(
                        "Trusted model bindings do not match the selected catalog entry".into(),
                    );
                }
            }
            let path = package_file(root, &entry.resource)?;
            let source = read_verified(&path, &entry.sha256, MAX_MODEL_BYTES, &entry.resource)?;
            model_bytes += source.len();
            if source.is_empty() || model_bytes > MAX_PACKAGE_MODEL_BYTES {
                return Err(
                    "Trusted model package has an empty resource or exceeds its model byte limit"
                        .into(),
                );
            }
            let model = TrustedModel {
                slot: index + 1,
                native_subcircuit: entry.native_subcircuit,
                hardware_model: entry.hardware_model,
                ports: entry.ports,
                source,
            };
            if models.insert(key, model).is_some() {
                return Err("Duplicate component identity in trusted model catalog".into());
            }
        }
        if !bindings.is_empty() {
            return Err("Trusted model bindings do not match the selected catalog".into());
        }
        Ok(Self(models))
    }

    pub fn resolve(&self, component: &ComponentIdentity) -> Result<&TrustedModel, SimError> {
        let key = Component::from_identity(component)?;
        self.0.get(&key).ok_or(SimError::UnboundModel)
    }
}

impl TrustedModel {
    pub(super) fn slot(&self) -> Result<u8, SimError> {
        u8::try_from(self.slot).map_err(|_| SimError::UnboundModel)
    }

    pub fn native_subcircuit(&self) -> &str {
        &self.native_subcircuit
    }

    pub fn hardware_model(&self) -> Option<&str> {
        self.hardware_model.as_deref()
    }

    pub fn ports(&self) -> &BTreeMap<String, String> {
        &self.ports
    }

    pub fn source(&self) -> &[u8] {
        &self.source
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::atomic::{AtomicU64, Ordering};

    const SOURCE: &[u8] = b".subckt EDU_R p n\nR1 p n 1k\n.ends EDU_R\n";
    static NEXT_PACKAGE: AtomicU64 = AtomicU64::new(0);

    struct Fixture {
        root: std::path::PathBuf,
        catalog: String,
        bindings: String,
    }

    impl Fixture {
        fn new(resource: &str) -> Self {
            let root = std::env::temp_dir().join(format!(
                "cirnet-native-model-{}-{}",
                std::process::id(),
                NEXT_PACKAGE.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&root).unwrap();
            let catalog = serde_json::to_vec(&json!({
                "schema_version": 1,
                "library": {"id": "examples", "version": "1.0.0"},
                "models": [{
                    "component_id": "resistor", "revision": "1", "variant": "educational",
                    "native_subcircuit": "EDU_R", "resource": resource,
                    "sha256": digest(SOURCE), "ports": {"A": "p", "B": "n"},
                    "hardware_model": "RESISTOR_AXIAL"
                }]
            }))
            .unwrap();
            let catalog_sha = digest(&catalog);
            let bindings = serde_json::to_vec(&json!({
                "version": 1,
                "bindings": [{"component": identity("examples", &catalog_sha, "resistor"),
                             "model": "RESISTOR_AXIAL", "ports": {"A": "p", "B": "n"}}]
            }))
            .unwrap();
            fs::create_dir(root.join("models")).unwrap();
            fs::write(root.join("models/resistor.cir"), SOURCE).unwrap();
            fs::write(root.join("catalog.json"), catalog).unwrap();
            fs::write(root.join("bindings.json"), &bindings).unwrap();
            Self {
                root,
                catalog: catalog_sha,
                bindings: digest(&bindings),
            }
        }

        fn load(&self) -> Result<TrustedModelPackage, String> {
            TrustedModelPackage::load(&self.root, &self.catalog, &self.bindings)
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    fn digest(bytes: &[u8]) -> String {
        format!("{:x}", Sha256::digest(bytes))
    }

    fn identity(id: &str, sha256: &str, component_id: &str) -> serde_json::Value {
        json!({
            "library": {"id": id, "version": "1.0.0", "sha256": sha256},
            "component_id": component_id, "revision": "1", "variant": "educational"
        })
    }

    #[test]
    fn resolves_pinned_resource_by_exact_identity() {
        let fixture = Fixture::new("models/resistor.cir");
        let package = fixture.load().unwrap();
        let mut component = serde_json::from_value::<ComponentIdentity>(identity(
            "examples",
            &fixture.catalog,
            "resistor",
        ))
        .unwrap();
        let model = package.resolve(&component).unwrap();
        assert_eq!(model.native_subcircuit(), "EDU_R");
        assert_eq!(model.hardware_model(), Some("RESISTOR_AXIAL"));
        assert_eq!(model.ports().get("A").map(String::as_str), Some("p"));
        fs::write(fixture.root.join("models/resistor.cir"), b"altered").unwrap();
        assert_eq!(model.source(), SOURCE);
        assert!(fixture.load().is_err());
        component.revision = Some("2".into());
        assert!(matches!(
            package.resolve(&component),
            Err(SimError::UnboundModel)
        ));
    }

    #[test]
    fn rejects_unpinned_or_inconsistent_bindings() {
        let mut fixture = Fixture::new("models/resistor.cir");
        let path = fixture.root.join("bindings.json");
        let mut changed =
            serde_json::from_slice::<serde_json::Value>(&fs::read(&path).unwrap()).unwrap();
        changed["bindings"][0]["ports"]["A"] = json!("different");
        let bytes = serde_json::to_vec(&changed).unwrap();
        fs::write(path, &bytes).unwrap();
        assert!(fixture.load().err().unwrap().contains("SHA-256"));
        fixture.bindings = digest(&bytes);
        assert!(fixture.load().err().unwrap().contains("do not match"));
    }

    #[test]
    fn rejects_noncanonical_resource_paths() {
        let fixture = Fixture::new("models/../resistor.cir");
        assert!(fixture.load().err().unwrap().contains("resource path"));
    }

    #[test]
    #[ignore = "requires the separately checked out NHSPICE model package with approved digests"]
    fn loads_educational_model_package() {
        let path = std::env::var_os("CIRNET_NHSPICE_MODEL_PACKAGE").unwrap();
        let catalog = std::env::var("CIRNET_NHSPICE_MODEL_CATALOG_SHA256").unwrap();
        let bindings = std::env::var("CIRNET_NHSPICE_MODEL_BINDINGS_SHA256").unwrap();
        let package = TrustedModelPackage::load(Path::new(&path), &catalog, &bindings).unwrap();
        for (id, name, qualified) in [
            ("hc08", "EDU_HC08", true),
            ("led", "EDU_LED", true),
            ("clock", "EDU_CLOCK", true),
            ("switch", "EDU_SWITCH", true),
            ("resistor", "EDU_RESISTOR", true),
            ("capacitor", "EDU_CAPACITOR", false),
            ("inductor", "EDU_INDUCTOR", false),
        ] {
            let component =
                serde_json::from_value(identity("nhspice-educational", &catalog, id)).unwrap();
            let model = package.resolve(&component).unwrap();
            assert_eq!(model.native_subcircuit(), name);
            assert_eq!(model.hardware_model().is_some(), qualified);
            assert!(!model.source().is_empty());
        }
    }
}
