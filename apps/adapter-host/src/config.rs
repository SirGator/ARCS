use std::collections::HashSet;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use arcs::adapters::{AdapterGrant, CapabilityId};
use arcs::core::{MAX_SOURCE_REFERENCE_BYTES, SchemaId, SchemaRegistry};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;

use crate::HostError;

pub(crate) const HOST_ID: &str = "arcs.host";
pub(crate) const PIPELINE_ID: &str = "arcs.host.pipeline";
pub(crate) const RUNTIME_ID: &str = "arcs.host.runtime";
pub(crate) const PLAN_ID: &str = "arcs.host.plan";
pub(crate) const DEFINITION_SCHEMA: &str = "arcs.input.host_request.v1";
pub(crate) const TRANSFORM_DEFINITION_SCHEMA: &str = "arcs.input.host_transform.v1";

fn default_node() -> String {
    "adapter-host".into()
}
fn default_timeout() -> u64 {
    5000
}
fn one() -> u32 {
    1
}
fn default_batch() -> u32 {
    1000
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostConfig {
    pub config_version: u32,
    pub database: PathBuf,
    /// Tresor der Geheimnisse; eigene Datei außerhalb des Artefaktnetzes.
    #[serde(default)]
    pub secret_vault: Option<PathBuf>,
    #[serde(default = "default_node")]
    pub node_id: String,
    #[serde(default)]
    pub schemas: Vec<PathBuf>,
    pub adapters: Vec<AdapterConfig>,
    #[serde(default)]
    pub polling: PollingConfig,
    #[serde(default)]
    pub resource_pools: crate::resource_policy::ResourceQuantities,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AdapterConfig {
    pub program: PathBuf,
    #[serde(default)]
    pub args: Vec<Argument>,
    /// Namen freigegebener Variablen; Werte werden niemals gespeichert.
    #[serde(default)]
    pub inherit_env: Vec<String>,
    /// Logical capacities used by this adapter while participating in Reason V2.
    #[serde(default)]
    pub reasoning_resources: crate::resource_policy::ResourceQuantities,
    #[serde(default)]
    pub reasoning_reconnect: Option<arcs::adapters::reconnect::ReconnectPolicy>,
    pub profile: Option<PathBuf>,
    pub working_directory: Option<PathBuf>,
    pub grant_file: PathBuf,
    #[serde(default = "default_timeout")]
    pub timeout_ms: u64,
    #[serde(default)]
    pub requests: Vec<RequestConfig>,
    #[serde(default)]
    pub transforms: Vec<TransformConfig>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub enum Argument {
    Literal(String),
    File(PathArgument),
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PathArgument {
    pub path: PathBuf,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PollingConfig {
    #[serde(default = "one")]
    pub rounds: u32,
    #[serde(default)]
    pub interval_ms: u64,
    #[serde(default = "default_batch")]
    pub max_observations_per_adapter: u32,
    #[serde(default = "default_batch")]
    pub max_inputs_per_adapter: u32,
}

impl Default for PollingConfig {
    fn default() -> Self {
        Self {
            rounds: 1,
            interval_ms: 0,
            max_observations_per_adapter: 1000,
            max_inputs_per_adapter: 1000,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RequestConfig {
    pub id: String,
    pub capability_id: CapabilityId,
    pub input_schema_id: SchemaId,
    pub response_schema_id: SchemaId,
    pub subject: String,
    pub payload: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TransformConfig {
    pub id: String,
    pub capability_id: CapabilityId,
    pub input_schema_id: SchemaId,
    pub output_schema_id: SchemaId,
    pub subject: String,
    pub payload: Value,
}

pub(crate) struct PreparedConfig {
    pub database: PathBuf,
    pub secret_vault: Option<PathBuf>,
    pub node_id: String,
    pub schemas: SchemaRegistry,
    pub adapters: Vec<PreparedAdapter>,
    pub polling: PollingConfig,
    pub resource_pools: crate::resource_policy::ResourceQuantities,
}

#[derive(Clone)]
pub(crate) struct PreparedAdapter {
    pub reasoning_reconnect: Option<arcs::adapters::reconnect::ReconnectPolicy>,
    pub program: PathBuf,
    pub args: Vec<OsString>,
    pub inherit_env: Vec<String>,
    pub reasoning_resources: crate::resource_policy::ResourceQuantities,
    pub working_directory: PathBuf,
    pub grant: AdapterGrant,
    pub timeout_ms: u64,
    pub requests: Vec<RequestConfig>,
    pub transforms: Vec<TransformConfig>,
}

impl PreparedAdapter {
    pub(crate) fn command(&self) -> std::process::Command {
        let mut command = std::process::Command::new(&self.program);
        crate::process_environment::configure(&mut command, &self.inherit_env);
        command
            .args(&self.args)
            .current_dir(&self.working_directory);
        command
    }
}

fn invalid(message: impl Into<String>) -> HostError {
    HostError::InvalidConfig(message.into())
}

fn read_json<T: DeserializeOwned>(path: &Path) -> Result<T, HostError> {
    let bytes = std::fs::read(path).map_err(|source| HostError::Io {
        path: path.into(),
        source,
    })?;
    serde_json::from_slice(&bytes).map_err(|source| HostError::Json {
        path: path.into(),
        source,
    })
}

fn resolve(base: &Path, path: &Path) -> Result<PathBuf, HostError> {
    if path.as_os_str().is_empty() {
        return Err(invalid("empty filesystem path"));
    }
    Ok(base.join(path))
}

fn require_file(path: &Path) -> Result<(), HostError> {
    let metadata = std::fs::metadata(path).map_err(|source| HostError::Io {
        path: path.into(),
        source,
    })?;
    if !metadata.is_file() {
        return Err(invalid(format!("{} is not a file", path.display())));
    }
    Ok(())
}

fn identifier(value: &str, maximum: usize) -> bool {
    !value.is_empty()
        && value.len() <= maximum
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

fn read_host_config(path: &Path) -> Result<(PathBuf, HostConfig), HostError> {
    let path = path.canonicalize().map_err(|source| HostError::Io {
        path: path.into(),
        source,
    })?;
    let config: HostConfig = read_json(&path)?;
    if config.config_version != 1 {
        return Err(invalid("supported config_version is 1"));
    }
    Ok((path, config))
}

fn bundled_schemas() -> Result<SchemaRegistry, HostError> {
    SchemaRegistry::with_bundled_schemas().map_err(|source| HostError::Schema {
        path: "<bundled>".into(),
        source,
    })
}

pub(crate) fn open_store(database: &Path) -> Result<arcs::store::SqliteArtifactStore, HostError> {
    if let Some(parent) = database.parent() {
        std::fs::create_dir_all(parent).map_err(|source| HostError::Io {
            path: parent.into(),
            source,
        })?;
    }
    arcs::store::SqliteArtifactStore::open(database).map_err(HostError::Store)
}

/// Statusabfragen verwenden ausschließlich die gebündelten Core-Verträge.
/// Die Adapterinstallation kann während einer Wartung unvollständig sein.
pub(crate) fn open_status_store(
    path: &Path,
) -> Result<(arcs::store::SqliteArtifactStore, SchemaRegistry), HostError> {
    let (path, config) = read_host_config(path)?;
    let base = path.parent().expect("canonical config has a parent");
    let schemas = bundled_schemas()?;
    let store = open_store(&resolve(base, &config.database)?)?;
    store.bind_schemas(&schemas).map_err(HostError::Store)?;
    Ok((store, schemas))
}

impl PreparedConfig {
    /// Dateien und statische Konfiguration vor Datenbank und Childs prüfen.
    pub fn load(path: &Path) -> Result<Self, HostError> {
        let (path, config) = read_host_config(path)?;
        let base = path.parent().expect("canonical config has a parent");
        crate::resource_policy::validate(&config.resource_pools, None)?;
        if !identifier(&config.node_id, 64) {
            return Err(invalid(
                "node_id must contain 1..64 ASCII letters, digits, '.', '_' or '-'",
            ));
        }
        if config.adapters.is_empty() {
            return Err(invalid("at least one adapter is required"));
        }
        if config.polling.rounds == 0
            || config.polling.max_observations_per_adapter == 0
            || config.polling.max_inputs_per_adapter == 0
            || config.polling.interval_ms > 60_000
        {
            return Err(invalid(
                "polling rounds and batch size must be positive; interval_ms must be <= 60000",
            ));
        }
        let database = resolve(base, &config.database)?;
        let secret_vault = config
            .secret_vault
            .as_ref()
            .map(|path| resolve(base, path))
            .transpose()?;
        let mut schemas = bundled_schemas()?;
        schemas
            .register_json(include_str!("../schemas/request-definition.schema.json"))
            .map_err(|source| HostError::Schema {
                path: "<host-request>".into(),
                source,
            })?;
        schemas
            .register_json(include_str!("../schemas/transform-definition.schema.json"))
            .map_err(|source| HostError::Schema {
                path: "<host-transform>".into(),
                source,
            })?;
        schemas
            .register_json(include_str!("../schemas/pipeline-record.schema.json"))
            .map_err(|source| HostError::Schema {
                path: "<host-pipeline>".into(),
                source,
            })?;
        schemas
            .register_json(include_str!("../schemas/runtime-definition.schema.json"))
            .map_err(|source| HostError::Schema {
                path: "<host-runtime>".into(),
                source,
            })?;
        schemas
            .register_json(include_str!("../schemas/goal-assessment.schema.json"))
            .map_err(|source| HostError::Schema {
                path: "<host-goal-assessment>".into(),
                source,
            })?;
        for path in config.schemas {
            let path = resolve(base, &path)?;
            let document = std::fs::read_to_string(&path).map_err(|source| HostError::Io {
                path: path.clone(),
                source,
            })?;
            schemas
                .register_json(&document)
                .map_err(|source| HostError::Schema { path, source })?;
        }
        if config
            .adapters
            .iter()
            .filter(|adapter| adapter.reasoning_reconnect.is_some())
            .count()
            > 16
        {
            return Err(invalid(
                "at most 16 automatic reconnect installations per host",
            ));
        }
        for adapter in &config.adapters {
            if let Some(policy) = &adapter.reasoning_reconnect {
                policy
                    .validate()
                    .map_err(|_| invalid("invalid reasoning_reconnect policy"))?;
            }
        }
        let mut adapter_ids = HashSet::new();
        let mut request_ids = HashSet::new();
        let mut adapters = Vec::new();
        for adapter in config.adapters {
            crate::resource_policy::validate(
                &config.resource_pools,
                Some(&adapter.reasoning_resources),
            )?;
            crate::process_environment::validate(&adapter.inherit_env)?;
            if !(1..=3_600_000).contains(&adapter.timeout_ms) {
                return Err(invalid("timeout_ms must be 1..3600000"));
            }
            let program = resolve(base, &adapter.program)?;
            require_file(&program)?;
            let working_directory = resolve(
                base,
                adapter
                    .working_directory
                    .as_deref()
                    .unwrap_or(Path::new(".")),
            )?;
            if !working_directory.is_dir() {
                return Err(invalid(format!(
                    "{} is not a directory",
                    working_directory.display()
                )));
            }
            let mut args = Vec::new();
            if let Some(profile) = adapter.profile {
                let profile = resolve(base, &profile)?;
                require_file(&profile)?;
                args.push(profile.into_os_string());
            }
            for argument in adapter.args {
                args.push(match argument {
                    Argument::Literal(value) => value.into(),
                    Argument::File(value) => resolve(base, &value.path)?.into_os_string(),
                });
            }
            let grant: AdapterGrant = read_json(&resolve(base, &adapter.grant_file)?)?;
            if [
                HOST_ID,
                PIPELINE_ID,
                arcs::transform::PROJECTION_PUBLISHER,
                RUNTIME_ID,
                PLAN_ID,
                arcs::runtime::reservations::PUBLISHER,
                arcs::reasoning::selection::PUBLISHER,
                arcs::reasoning::attempts::PUBLISHER,
                arcs::reasoning::recovery::PUBLISHER,
                arcs::reasoning::plan_availability::PUBLISHER,
                arcs::adapters::reconnect::PUBLISHER,
                arcs::memory::PUBLISHER,
            ]
            .contains(&grant.adapter_id.0.as_str())
                || !adapter_ids.insert(grant.adapter_id.clone())
            {
                return Err(invalid(format!(
                    "duplicate or reserved adapter ID {}",
                    grant.adapter_id.0
                )));
            }
            let capabilities: HashSet<_> = grant.enabled_capabilities.iter().collect();
            let permissions: HashSet<_> = grant.granted_permissions.iter().collect();
            if capabilities.is_empty()
                || capabilities.len() != grant.enabled_capabilities.len()
                || permissions.len() != grant.granted_permissions.len()
                || grant.max_payload_bytes == 0
                || !(1..=MAX_SOURCE_REFERENCE_BYTES).contains(&grant.max_external_reference_bytes)
            {
                return Err(invalid(format!("invalid grant for {}", grant.adapter_id.0)));
            }
            if let Some(limits) = grant.data_limits
                && (!limits.is_valid()
                    || !grant
                        .granted_permissions
                        .iter()
                        .any(|permission| permission == "data.read"))
            {
                return Err(invalid(format!(
                    "invalid data limits or missing data.read permission for {}",
                    grant.adapter_id.0
                )));
            }
            if let Some(limits) = &grant.input_data_limits
                && (!limits.is_valid()
                    || !grant
                        .granted_permissions
                        .iter()
                        .any(|permission| permission == "data.receive"))
            {
                return Err(invalid(
                    "invalid input data limits or missing data.receive permission",
                ));
            }
            for request in &adapter.requests {
                if !identifier(&request.id, 64) || !request_ids.insert(request.id.clone()) {
                    return Err(invalid(
                        "request IDs must be globally unique and contain 1..64 ASCII letters, digits, '.', '_' or '-'",
                    ));
                }
                if request.subject.trim().is_empty() || request.subject.len() > 256 {
                    return Err(invalid(format!(
                        "request {} needs a subject of 1..256 bytes",
                        request.id
                    )));
                }
                if !capabilities.contains(&request.capability_id) {
                    return Err(invalid(format!(
                        "request {} capability is not enabled by the grant",
                        request.id
                    )));
                }
                if schemas.get(&request.response_schema_id).is_none() {
                    return Err(invalid(format!(
                        "unknown response schema for request {}",
                        request.id
                    )));
                }
                schemas
                    .validate(&request.input_schema_id, &request.payload)
                    .map_err(|violations| {
                        invalid(format!("request {} payload: {violations:?}", request.id))
                    })?;
                if serde_json::to_vec(&request.payload)
                    .map_err(|source| HostError::Json {
                        path: path.clone(),
                        source,
                    })?
                    .len()
                    > 60 * 1024
                {
                    return Err(invalid(format!(
                        "request {} payload exceeds 60 KiB",
                        request.id
                    )));
                }
            }
            for transform in &adapter.transforms {
                if !identifier(&transform.id, 64) || !request_ids.insert(transform.id.clone()) {
                    return Err(invalid(
                        "request and transform IDs must be globally unique and use 1..64 ASCII letters, digits, '.', '_' or '-'",
                    ));
                }
                if transform.subject.trim().is_empty()
                    || transform.subject.len() > 256
                    || transform.subject.chars().any(char::is_control)
                {
                    return Err(invalid(format!(
                        "invalid subject for transform {}",
                        transform.id
                    )));
                }
                if !capabilities.contains(&transform.capability_id) {
                    return Err(invalid(format!(
                        "transform {} capability is not enabled",
                        transform.id
                    )));
                }
                if schemas.get(&transform.output_schema_id).is_none() {
                    return Err(invalid(format!(
                        "unknown output schema for transform {}",
                        transform.id
                    )));
                }
                schemas
                    .validate(&transform.input_schema_id, &transform.payload)
                    .map_err(|violations| {
                        invalid(format!(
                            "transform {} payload: {violations:?}",
                            transform.id
                        ))
                    })?;
                if serde_json::to_vec(&transform.payload)
                    .map_err(|source| HostError::Json {
                        path: path.clone(),
                        source,
                    })?
                    .len()
                    > 60 * 1024
                {
                    return Err(invalid(format!(
                        "transform {} input exceeds 60 KiB",
                        transform.id
                    )));
                }
            }
            adapters.push(PreparedAdapter {
                reasoning_reconnect: adapter.reasoning_reconnect,
                program,
                args,
                inherit_env: adapter.inherit_env,
                reasoning_resources: adapter.reasoning_resources,
                working_directory,
                grant,
                timeout_ms: adapter.timeout_ms,
                requests: adapter.requests,
                transforms: adapter.transforms,
            });
        }
        Ok(Self {
            database,
            secret_vault,
            node_id: config.node_id,
            schemas,
            adapters,
            polling: config.polling,
            resource_pools: config.resource_pools,
        })
    }
}
