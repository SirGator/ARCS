use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

use arcs::adapters::{AdapterManifest, CapabilityContract, CapabilityRef};
use arcs::core::SchemaId;
use arcs::reasoning::{ReasoningMethod, ReasoningResources};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{Host, HostError};

fn concurrency() -> usize {
    1
}

fn interval() -> u64 {
    100
}
fn batch() -> usize {
    100
}
fn events() -> usize {
    1000
}
fn capacity() -> usize {
    1000
}
fn heartbeat_interval() -> u64 {
    super::liveness::DEFAULT_HEARTBEAT_INTERVAL_MS
}
fn heartbeat_max_age() -> u64 {
    super::liveness::DEFAULT_HEARTBEAT_MAX_AGE_MS
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeConfig {
    pub config_version: u32,
    pub runtime_id: String,
    pub journal: PathBuf,
    #[serde(default = "interval")]
    pub interval_ms: u64,
    #[serde(default = "events")]
    pub max_events_per_tick: usize,
    #[serde(default = "batch")]
    pub max_jobs_per_tick: usize,
    /// Maximale Zahl laufender Reasoning-Worker pro Host-Zulassung.
    #[serde(default = "concurrency")]
    pub max_concurrent_reasoning: usize,
    /// Host-wide admission limit for nonblocking goal-source queries.
    #[serde(default = "concurrency")]
    pub max_concurrent_requests: usize,
    #[serde(default = "concurrency")]
    pub max_concurrent_transforms: usize,
    #[serde(default = "capacity")]
    pub max_pending_jobs: usize,
    /// Abstand zweier Herzschläge der Host-Instanz.
    #[serde(default = "heartbeat_interval")]
    pub heartbeat_interval_ms: u64,
    /// Alter, bis zu dem die Instanz als abwesend gilt.
    #[serde(default = "heartbeat_max_age")]
    pub heartbeat_max_age_ms: u64,
    pub routes: Vec<ReasoningRoute>,
    /// Optionale betriebliche Prozessketten.
    ///
    /// Eine Kette verbindet Stufen mit Routen. Sie beschreibt den fachlichen
    /// Ablauf als Artefakt, nicht als Sonderlogik im Host.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub processes: Vec<super::process::ProcessChain>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReasoningRoute {
    pub id: String,
    /// Betreiberpriorität 0..3; 0 bleibt in bestehenden Definitionen unsichtbar.
    #[serde(default, skip_serializing_if = "is_default_priority")]
    pub priority: u8,
    /// Gesamte Lebensdauer ab Aufnahme, einschließlich Wartephasen und Ausfällen.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_lifetime_ms: Option<u64>,
    /// Distinct Reasoning request IDs admitted for a task and its plan descendants.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_reasoning_requests: Option<u32>,
    /// Kumulative Obergrenzen der Reasoning-Anfragen dieser Task-Sequenz.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_budget: Option<arcs::runtime::work_context::WorkBudget>,
    pub source: CapabilityRef,
    pub input_schema_id: SchemaId,
    pub payload_fields: Vec<String>,
    pub reasoner: CapabilityRef,
    pub method: ReasoningMethod,
    pub objective: String,
    pub target_schema_id: SchemaId,
    #[serde(default)]
    pub allowed_capabilities: Vec<CapabilityRef>,
    pub constraints: Value,
    pub budget: ReasoningResources,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoner_selection: Option<super::reasoner_selection::ReasonerRouting>,
    /// Ordered, bounded alternatives after evidenced transient adapter failure.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_recovery: Option<arcs::reasoning::recovery::RecoveryPolicy>,
    /// Voraussetzungen derselben unveränderlichen Eingabe; leere Listen bleiben
    /// für vorhandene Routen auch in der gespeicherten Identität unsichtbar.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dependencies: Vec<super::dependencies::TaskDependency>,
    /// Generated during plan compilation, never accepted in operator routes.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub dependency_transforms: BTreeMap<String, super::dependencies::DependencyTransform>,
    /// Optionale, dauerhafte Aktivierungsbedingung vor dem ersten Schritt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activation: Option<super::scheduler::Activation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recurrence: Option<super::scheduler::Recurrence>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory: Option<arcs::reasoning::context::MemoryPolicy>,
    /// Ohne diese Option bleibt die Route eine reine Reasoning-/Review-Route.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal: Option<super::goal::GoalConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<super::planning::PlanningConfig>,
}

fn is_default_priority(priority: &u8) -> bool {
    *priority == 0
}

pub(super) fn invalid(message: impl Into<String>) -> HostError {
    HostError::InvalidConfig(format!("task runtime: {}", message.into()))
}
pub(super) fn identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
}
impl RuntimeConfig {
    pub fn load(path: impl AsRef<Path>) -> Result<Self, HostError> {
        let path = path
            .as_ref()
            .canonicalize()
            .map_err(|source| HostError::Io {
                path: path.as_ref().into(),
                source,
            })?;
        let bytes = std::fs::read(&path).map_err(|source| HostError::Io {
            path: path.clone(),
            source,
        })?;
        let mut config: Self =
            serde_json::from_slice(&bytes).map_err(|source| HostError::Json {
                path: path.clone(),
                source,
            })?;
        if config.journal.as_os_str().is_empty() {
            return Err(invalid("empty journal path"));
        }
        config.journal = path.parent().unwrap().join(&config.journal);
        Ok(config)
    }

    pub(super) fn identity(&self, host: &Host) -> Result<Value, HostError> {
        if self.config_version != 1
            || !identifier(&self.runtime_id)
            || !(1..=60_000).contains(&self.interval_ms)
            || !(1..=10_000).contains(&self.max_events_per_tick)
            || !(1..=1000).contains(&self.max_jobs_per_tick)
            || !(1..=32).contains(&self.max_concurrent_reasoning)
            || !(1..=32).contains(&self.max_concurrent_requests)
            || !(1..=32).contains(&self.max_concurrent_transforms)
            || !(1..=32).contains(&self.routes.len())
            || !(self.routes.len()..=100_000).contains(&self.max_pending_jobs)
            || !(10..=3_600_000).contains(&self.heartbeat_interval_ms)
            || !(self.heartbeat_interval_ms..=86_400_000).contains(&self.heartbeat_max_age_ms)
        {
            return Err(invalid(
                "invalid version, identity, polling limits, capacity or routes",
            ));
        }
        let mut ids = HashSet::new();
        let mut manifests: BTreeMap<String, AdapterManifest> = BTreeMap::new();
        for route in &self.routes {
            if !ids.insert(&route.id) {
                return Err(invalid("duplicate route ID"));
            }
            validate_route_contract(host, route, &mut manifests)?;
            if let Some(recurrence) = &route.recurrence {
                recurrence.validate(route)?;
            }
            if let Some(plan) = &route.plan {
                plan.validate(host, route, &mut manifests)?;
            }
        }
        let required: usize = self.routes.iter().map(ReasoningRoute::queue_slots).sum();
        if self.max_pending_jobs < required {
            return Err(invalid(
                "queue capacity must cover route jobs and their maximum plan expansions",
            ));
        }
        super::dependencies::validate_routes(&self.routes)?;
        super::process::validate_chains(&self.processes, &self.routes, host.schemas())?;
        let resources = self
            .routes
            .iter()
            .flat_map(|r| {
                r.goal.iter().chain(
                    r.plan
                        .iter()
                        .flat_map(|p| p.templates.iter().filter_map(|t| t.route.goal.as_ref())),
                )
            })
            .flat_map(|g| g.exclusive_resources.iter())
            .collect::<HashSet<_>>();
        if resources.len() > 256 {
            return Err(invalid(
                "at most 256 exclusive resource identifiers per runtime",
            ));
        }
        // Polling budgets may change. Task semantics and actual manifests may not.
        // Ketten erscheinen nur in der Identität, wenn sie vorhanden sind.
        // Eine Laufzeit ohne Ketten behält damit ihre bisherige Identität.
        let mut identity =
            json!({"runtime_id":self.runtime_id,"routes":self.routes,"manifests":manifests});
        if !self.processes.is_empty() {
            identity["processes"] = json!(self.processes);
        }
        Ok(identity)
    }
}

/// Gemeinsame Vertragsprüfung für feste Routen und freigegebene Schrittvorlagen.
pub(super) fn validate_route_contract(
    host: &Host,
    route: &ReasoningRoute,
    manifests: &mut BTreeMap<String, AdapterManifest>,
) -> Result<(), HostError> {
    if let Some(activation) = &route.activation {
        activation.validate(host, manifests)?;
    }
    if !route.dependency_transforms.is_empty() {
        return Err(invalid(
            "route dependency transforms are reserved for compiled plans",
        ));
    }
    if let Some(budget) = route.task_budget {
        budget
            .validate()
            .map_err(|error| invalid(format!("route {} task_budget: {error:?}", route.id)))?;
        if budget.max_cost_micros != 0 {
            return Err(invalid(format!(
                "route {} task_budget.max_cost_micros needs a price bound before dispatch",
                route.id
            )));
        }
    }
    let mut fields = HashSet::new();
    if !identifier(&route.id)
        || route.priority > 3
        || route.max_reasoning_requests == Some(0)
        || route
            .max_lifetime_ms
            .is_some_and(|ms| !(1..=315_576_000_000).contains(&ms))
        || route.objective.trim().is_empty()
        || route.objective.len() > 4096
        || route.payload_fields.is_empty()
        || route
            .payload_fields
            .iter()
            .any(|field| field.trim().is_empty() || !fields.insert(field))
        || !route.budget.supports(route.method)
        || route
            .constraints
            .get(arcs::reasoning::selection::CONSTRAINT)
            .is_some()
        || route
            .constraints
            .get(arcs::reasoning::recovery::CONSTRAINT)
            .is_some()
    {
        return Err(invalid(format!("invalid route {}", route.id)));
    }
    let (source, descriptor) = host
        .registry()
        .authorized_capability(&route.source.adapter_id, &route.source.capability_id)
        .map_err(HostError::Registration)?;
    if !matches!(&descriptor.contract, CapabilityContract::Input {emits} | CapabilityContract::Observe {emits}
        if emits.as_slice() == std::slice::from_ref(&route.input_schema_id))
    {
        return Err(invalid(
            "source must Input or Observe exactly the configured schema",
        ));
    }
    manifests.insert(route.source.adapter_id.0.clone(), source.manifest().clone());
    let (reasoner, descriptor) = host
        .registry()
        .authorized_capability(&route.reasoner.adapter_id, &route.reasoner.capability_id)
        .map_err(HostError::Registration)?;
    if !descriptor.contract.is_reasoning()
        || !descriptor
            .contract
            .emitted_schemas()
            .contains(&route.target_schema_id)
    {
        return Err(invalid("reasoner contract does not match target schema"));
    }
    let limits = reasoner
        .grant()
        .reasoning_limits_v2
        .as_ref()
        .ok_or_else(|| invalid("reasoner needs V2 limits"))?;
    if !limits.methods.contains(&route.method) || !route.budget.fits_within(&limits.resources) {
        return Err(invalid("route method or budget exceeds reasoning grant"));
    }
    let schema = host
        .schemas()
        .get(&route.target_schema_id)
        .ok_or_else(|| invalid("unknown target schema"))?;
    if schema.artifact_type != "candidate" && !schema.artifact_type.ends_with("_candidate") {
        return Err(invalid("target schema must describe candidates"));
    }
    manifests.insert(
        route.reasoner.adapter_id.0.clone(),
        reasoner.manifest().clone(),
    );
    if let Some(routing) = &route.reasoner_selection {
        routing.validate(host, route, manifests)?;
    }
    if let Some(recovery) = &route.reasoning_recovery {
        recovery
            .validate(host.registry(), host.schemas(), &route.target_schema_id)
            .map_err(HostError::Reasoning)?;
        for choice in &recovery.alternatives {
            let (adapter, _) = host
                .registry()
                .authorized_capability(
                    &choice.capability.adapter_id,
                    &choice.capability.capability_id,
                )
                .map_err(HostError::Registration)?;
            manifests.insert(
                adapter.manifest().adapter_id.0.clone(),
                adapter.manifest().clone(),
            );
        }
    }
    let mut allowed = HashSet::new();
    for capability in &route.allowed_capabilities {
        if !allowed.insert(capability) {
            return Err(invalid("duplicate allowed capability"));
        }
        let (registered, _) = host
            .registry()
            .authorized_capability(&capability.adapter_id, &capability.capability_id)
            .map_err(HostError::Registration)?;
        manifests.insert(
            capability.adapter_id.0.clone(),
            registered.manifest().clone(),
        );
    }
    if let Some(policy) = &route.memory {
        policy
            .validate(host.schemas())
            .map_err(HostError::Reasoning)?;
    }
    if let Some(goal) = &route.goal {
        goal.validate(host, route, manifests)?;
    }
    Ok(())
}
impl ReasoningRoute {
    pub(super) fn queue_slots(&self) -> usize {
        self.plan.as_ref().map_or(1, |plan| 1 + plan.max_steps)
    }
}
