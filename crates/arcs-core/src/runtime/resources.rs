//! Messung des Ressourcenverbrauchs pro Tätigkeit und gemeinsamem Dienst.
//!
//! CTX-07 verlangt eine Messung je Task und je gemeinsamem Dienst: RAM, VRAM,
//! Kontexttoken, Modellaufrufe, Latenz, Durchsatz und Kosten. Der Core erfindt
//! dabei keine Werte. Er protokolliert, was der Host oder ein Adapter gemeldet
//! hat, und führt die Werte je Geltungsbereich kumulativ zusammen.
//!
//! Der Vertrag hat drei Teile:
//!
//! - ein *Geltungsbereich* (`Task` oder `Service`), damit dieselbe Zählweise
//!   für eine einzelne Tätigkeit und für einen gemeinsam genutzten Dienst gilt,
//! - eine *Probe* als gemeldete Zuwächse, die addiert werden,
//! - ein *kumulativer Stand* als versioniertes Core-Artefakt, das die Historie
//!   der Zählungen erhalten bleibt.
//!
//! Die Grenzen werden nicht neu erfunden: Die Prüfung gegen ein Budget
//! verwendet das bestehende `WorkBudget` des Arbeitskontexts. Eine Grenze von
//! null bedeutet „kein eigenes Limit"; die wirksame Grenze bleibt dann beim
//! Grant des Adapters.

use serde::{Deserialize, Serialize};

use crate::core::security::{Classification, SecurityProfile};
use crate::core::{
    Actor, ActorType, Artifact, ArtifactId, Clock, Provenance, SchemaId, SchemaRegistry, Source,
    SourceClass, SourceKind, SubjectId, Trust, TrustLevel, VersionId, validate_artifact,
};
use crate::store::{SqliteArtifactStore, StoreError};

use super::work_context::WorkBudget;

#[cfg(test)]
mod tests;

/// Schema-Vertrag des kumulierten Ressourcenverbrauchs.
pub const SCHEMA: &str = "arcs.resource_usage.v1";
/// Erzeuger der Verbrauchsartefakte im Core.
pub const PUBLISHER: &str = "arcs.runtime.resources";

/// Obergrenze für die Kennung eines Geltungsbereichs.
pub const MAX_SCOPE_ID_BYTES: usize = 256;
/// Obergrenze für die Kennung des Meldenden.
pub const MAX_REPORTER_BYTES: usize = 256;

/// Zahl der Schreibversuche bei konkurrierenden Meldungen.
const MAX_RECORD_ATTEMPTS: usize = 4;

/// Geltungsbereich einer Verbrauchsmessung.
///
/// `Task` misst eine einzelne Tätigkeit, `Service` einen gemeinsam genutzten
/// Dienst. Beide benutzen denselben Zählvertrag; nur der Schlüssel unterscheidet
/// sie.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResourceScopeKind {
    /// Verbrauch einer einzelnen Tätigkeit.
    Task,
    /// Verbrauch eines gemeinsam genutzten Dienstes.
    Service,
}

impl ResourceScopeKind {
    /// Stabile Kurzbezeichnung für Protokolle und Berichte.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Task => "task",
            Self::Service => "service",
        }
    }
}

/// Ein Geltungsbereich der Verbrauchsmessung.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceScope {
    /// Runtime, deren Journal die Task-Kennung vergeben hat.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_id: Option<String>,
    pub kind: ResourceScopeKind,
    pub id: String,
}

impl ResourceScope {
    /// Geltungsbereich einer Tätigkeit.
    pub fn task(id: impl Into<String>) -> Self {
        Self {
            runtime_id: None,
            kind: ResourceScopeKind::Task,
            id: id.into(),
        }
    }

    /// Geltungsbereich einer in einem bestimmten Runtime-Journal gezählten Aufgabe.
    pub fn runtime_task(runtime_id: &str, task_sequence: u64) -> Self {
        Self {
            runtime_id: Some(runtime_id.to_owned()),
            ..Self::task(task_sequence.to_string())
        }
    }

    /// Geltungsbereich eines gemeinsam genutzten Dienstes.
    pub fn service(id: impl Into<String>) -> Self {
        Self {
            runtime_id: None,
            kind: ResourceScopeKind::Service,
            id: id.into(),
        }
    }

    /// Die gespeicherte v1-Nutzlast kennt nur Art und Kennung des Bereichs.
    fn payload_scope(&self) -> Self {
        // Der Längenpräfix hält auch Kennungen mit Doppelpunkten trennbar.
        match &self.runtime_id {
            Some(runtime) => Self {
                kind: self.kind,
                id: format!("{}:{runtime}:{}", runtime.len(), self.id),
                runtime_id: None,
            },
            None => self.clone(),
        }
    }

    /// Fachliches Subject; zugleich Schlüssel des Current-State-Zeigers.
    pub fn subject(&self) -> SubjectId {
        let kind = self.kind.as_str();
        match &self.runtime_id {
            Some(_) => SubjectId(format!(
                "resource:runtime:{kind}:{}",
                self.payload_scope().id
            )),
            None => SubjectId(format!("resource:{kind}:{}", self.id)),
        }
    }

    /// Stabile Artefaktidentität des Geltungsbereichs.
    ///
    /// Die Identität folgt allein dem Subject. Damit zählt der Store die
    /// Versionen je Geltungsbereich fort und ein Neustart findet denselben
    /// Stand wieder.
    fn artifact_id(&self) -> ArtifactId {
        ArtifactId(self.subject().0)
    }
}

/// Gemeldete Zuwächse eines Geltungsbereichs.
///
/// Eine Probe beschreibt nur das Delta seit der letzten Meldung. Sie wird
/// kumulativ auf den gespeicherten Stand addiert.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResourceSample {
    pub scope: ResourceScope,
    /// Verbrauchte Kontexttoken.
    pub context_tokens: u64,
    /// Ausgeführte Modellaufrufe.
    pub model_calls: u64,
    /// Verbrauchte Laufzeit in Millisekunden.
    pub wall_clock_ms: u64,
    /// Ausgeführte Operationen.
    pub operations: u64,
    /// Angefallene Kosten in Mikroeinheiten.
    pub cost_micros: u64,
    /// Vom Host gemeldeter RAM-Bedarf.
    pub ram_bytes: Option<u64>,
    /// Vom Host gemeldeter VRAM-Bedarf.
    pub vram_bytes: Option<u64>,
    /// Kennung des Meldenden, etwa der Host oder ein Adapter.
    pub reported_by: Option<String>,
}

impl ResourceSample {
    /// Erzeugt eine Probe für einen Geltungsbereich.
    pub fn new(scope: ResourceScope) -> Self {
        Self {
            scope,
            context_tokens: 0,
            model_calls: 0,
            wall_clock_ms: 0,
            operations: 0,
            cost_micros: 0,
            ram_bytes: None,
            vram_bytes: None,
            reported_by: None,
        }
    }
}

/// Kumulierter Verbrauch eines Geltungsbereichs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceUsage {
    pub scope: ResourceScope,
    pub context_tokens: u64,
    pub model_calls: u64,
    pub wall_clock_ms: u64,
    pub operations: u64,
    pub cost_micros: u64,
    /// Höchster gemeldeter RAM-Bedarf.
    pub peak_ram_bytes: Option<u64>,
    /// Höchster gemeldeter VRAM-Bedarf.
    pub peak_vram_bytes: Option<u64>,
    /// Zahl der verarbeiteten Proben.
    pub samples: u64,
    /// Version und Version-ID des gespeicherten Artefakts.
    pub version: u64,
    pub version_id: VersionId,
}

/// Dimension eines Ressourcenbudgets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BudgetDimension {
    ContextTokens,
    ModelCalls,
    WallClock,
    Cost,
}

impl BudgetDimension {
    /// Stabile Kurzbezeichnung für Protokolle und Berichte.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ContextTokens => "context_tokens",
            Self::ModelCalls => "model_calls",
            Self::WallClock => "wall_clock_ms",
            Self::Cost => "cost_micros",
        }
    }
}

/// Restliche Budgetreserven je Dimension.
///
/// `None` bedeutet: Für diese Dimension nennt das Budget keine eigene Grenze.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BudgetRemaining {
    pub context_tokens: Option<u64>,
    pub model_calls: Option<u64>,
    pub wall_clock_ms: Option<u64>,
    pub cost_micros: Option<u64>,
}

/// Ergebnis einer Budgetprüfung gegen den kumulierten Verbrauch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "verdict", rename_all = "snake_case")]
pub enum BudgetVerdict {
    /// Der Verbrauch liegt innerhalb des Budgets.
    Within { remaining: BudgetRemaining },
    /// Der Verbrauch hat eine Grenze überschritten.
    Exceeded {
        dimension: BudgetDimension,
        limit: u64,
        used: u64,
    },
}

impl BudgetVerdict {
    /// Meldet, ob eine Grenze überschritten wurde.
    pub fn is_exceeded(self) -> bool {
        matches!(self, Self::Exceeded { .. })
    }
}

/// Fehler der Verbrauchsmessung.
#[derive(Debug)]
pub enum ResourceError {
    /// Der Store hat die Meldung nicht angenommen.
    Store(StoreError),
    /// Die Meldung ist strukturell unzulässig.
    Invalid(String),
    /// Eine konkurrierende Meldung hat den Stand mehrfach verändert.
    Contended { scope: ResourceScope },
}

impl From<StoreError> for ResourceError {
    fn from(value: StoreError) -> Self {
        Self::Store(value)
    }
}

fn invalid(message: impl Into<String>) -> ResourceError {
    ResourceError::Invalid(message.into())
}

/// Dienst für die Messung des Ressourcenverbrauchs.
///
/// Der Dienst kennt keine Fachlogik und keine Aufgaben. Er addiert gemeldete
/// Zuwächse je Geltungsbereich, hält die Historie als Core-Artefakte fest und
/// prüft den kumulierten Stand gegen ein bestehendes Budget.
pub struct ResourceMeter<'a> {
    store: &'a SqliteArtifactStore,
    schemas: &'a SchemaRegistry,
    clock: &'a dyn Clock,
}

/// Eine Fortschreibung und der Stand, gegen den sie im Store verglichen wird.
struct PendingUsage {
    usage: ResourceUsage,
    artifact: Artifact,
    expected: (SubjectId, SchemaId, Option<VersionId>),
}

impl<'a> ResourceMeter<'a> {
    pub fn new(
        store: &'a SqliteArtifactStore,
        schemas: &'a SchemaRegistry,
        clock: &'a dyn Clock,
    ) -> Self {
        Self {
            store,
            schemas,
            clock,
        }
    }

    /// Nimmt eine gemeldete Probe in den kumulierten Stand auf.
    ///
    /// Der Stand wird optimistisch verglichen. Zwei gleichzeitige Meldungen
    /// für denselben Geltungsbereich werden nicht verworfen, sondern begrenzt
    /// oft wiederholt; erst wenn der Stand dabei erneut verändert wurde, meldet
    /// der Dienst eine Konkurrenz, statt eine Probe doppelt zu zählen.
    pub fn record(&self, sample: &ResourceSample) -> Result<ResourceUsage, ResourceError> {
        self.validate_sample(sample)?;
        self.retry(&sample.scope, || {
            let pending = self.prepare(sample)?;
            self.store.append_current_compared(
                &[pending.artifact],
                self.schemas,
                &[pending.expected],
            )?;
            Ok(pending.usage)
        })
    }

    /// Bucht dieselbe Messung gemeinsam auf Tätigkeit und Dienst. Die
    /// Rückgabe enthält die beiden gespeicherten Stände in dieser Reihenfolge.
    pub fn record_task_and_service(
        &self,
        sample: &ResourceSample,
        service: &ResourceScope,
    ) -> Result<(ResourceUsage, ResourceUsage), ResourceError> {
        if sample.scope.kind != ResourceScopeKind::Task
            || service.kind != ResourceScopeKind::Service
        {
            return Err(invalid("expected a task sample and a service scope"));
        }
        let service_sample = ResourceSample {
            scope: service.clone(),
            ..sample.clone()
        };
        self.validate_sample(sample)?;
        self.validate_sample(&service_sample)?;
        self.retry(&sample.scope, || {
            let task = self.prepare(sample)?;
            let service = self.prepare(&service_sample)?;
            self.store.append_current_compared(
                &[task.artifact, service.artifact],
                self.schemas,
                &[task.expected, service.expected],
            )?;
            Ok((task.usage, service.usage))
        })
    }

    fn prepare(&self, sample: &ResourceSample) -> Result<PendingUsage, ResourceError> {
        let subject = sample.scope.subject();
        let schema = SchemaId(SCHEMA.into());
        let current = self.store.current(&subject, &schema)?;
        let base = current
            .as_ref()
            .map(|artifact| Self::parse(artifact, &sample.scope))
            .transpose()?;
        let previous = current.map(|artifact| artifact.version_id);
        let mut usage = accumulate(base.as_ref(), sample);
        let artifact = self.build(&usage, previous.as_ref())?;
        usage.version_id = artifact.version_id.clone();
        Ok(PendingUsage {
            usage,
            artifact,
            expected: (subject, schema, previous),
        })
    }

    fn retry<T>(
        &self,
        scope: &ResourceScope,
        attempt: impl Fn() -> Result<T, ResourceError>,
    ) -> Result<T, ResourceError> {
        for _ in 0..MAX_RECORD_ATTEMPTS {
            match attempt() {
                Err(ResourceError::Store(StoreError::IdempotencyConflict)) => continue,
                result => return result,
            }
        }
        Err(ResourceError::Contended {
            scope: scope.clone(),
        })
    }

    /// Liest den kumulierten Stand eines Geltungsbereichs.
    pub fn usage(&self, scope: &ResourceScope) -> Result<Option<ResourceUsage>, ResourceError> {
        let artifact = self
            .store
            .current(&scope.subject(), &SchemaId(SCHEMA.into()))?;
        artifact
            .map(|artifact| Self::parse(&artifact, scope))
            .transpose()
    }

    /// Liest die vollständige Historie eines Geltungsbereichs.
    pub fn history(&self, scope: &ResourceScope) -> Result<Vec<ResourceUsage>, ResourceError> {
        let artifacts = self
            .store
            .history(&scope.subject(), &SchemaId(SCHEMA.into()))?;
        artifacts
            .iter()
            .map(|artifact| Self::parse(artifact, scope))
            .collect()
    }

    /// Prüft den kumulierten Stand gegen ein bestehendes Budget.
    ///
    /// Das Budget ist das des Arbeitskontexts. Eine Grenze von null nennt keine
    /// eigene Beschränkung; die Dimension bleibt dann unbegrenzt und die Prüfung
    /// entscheidet nicht nach ihr. Die Prüfung ist rein lesend und verändert
    /// keinen Stand.
    pub fn check(
        &self,
        scope: &ResourceScope,
        budget: &WorkBudget,
    ) -> Result<BudgetVerdict, ResourceError> {
        let usage = self.usage(scope)?;
        Ok(evaluate(usage.as_ref(), budget))
    }

    /// Wertet einen Stand gegen ein Budget aus.
    ///
    /// Die Reihenfolge der Dimensionen ist fest. Dadurch meldet eine Überschreitung
    /// immer dieselbe Dimension und bleibt für Berichte vergleichbar.
    pub fn evaluate_usage(usage: Option<&ResourceUsage>, budget: &WorkBudget) -> BudgetVerdict {
        evaluate(usage, budget)
    }

    fn validate_sample(&self, sample: &ResourceSample) -> Result<(), ResourceError> {
        check_text("scope.id", &sample.scope.id, MAX_SCOPE_ID_BYTES)?;
        if let Some(runtime) = &sample.scope.runtime_id {
            check_text("scope.runtime_id", runtime, MAX_SCOPE_ID_BYTES)?;
        }
        if let Some(reporter) = &sample.reported_by {
            check_text("reported_by", reporter, MAX_REPORTER_BYTES)?;
        }
        Ok(())
    }

    pub(super) fn parse(
        artifact: &Artifact,
        scope: &ResourceScope,
    ) -> Result<ResourceUsage, ResourceError> {
        if artifact.schema_id.0 != SCHEMA
            || artifact.created_by.actor_type != ActorType::System
            || artifact.created_by.id != PUBLISHER
            || artifact.source.kind != SourceKind::Internal
        {
            return Err(invalid("untrusted resource usage"));
        }
        let payload: ResourceUsagePayload = serde_json::from_value(artifact.payload.clone())
            .map_err(|error| invalid(format!("resource usage payload: {error}")))?;
        if payload.scope != scope.payload_scope()
            || artifact.artifact_id != scope.artifact_id()
            || artifact.version_id.0 != format!("{}:v{}", artifact.artifact_id.0, artifact.version)
            || artifact.subject.as_ref() != Some(&scope.subject())
        {
            return Err(invalid("resource usage identity changed"));
        }
        Ok(ResourceUsage {
            scope: scope.clone(),
            context_tokens: payload.context_tokens,
            model_calls: payload.model_calls,
            wall_clock_ms: payload.wall_clock_ms,
            operations: payload.operations,
            cost_micros: payload.cost_micros,
            peak_ram_bytes: payload.peak_ram_bytes,
            peak_vram_bytes: payload.peak_vram_bytes,
            samples: payload.samples,
            version: artifact.version,
            version_id: artifact.version_id.clone(),
        })
    }

    fn build(
        &self,
        usage: &ResourceUsage,
        previous: Option<&VersionId>,
    ) -> Result<Artifact, ResourceError> {
        let schema = self
            .schemas
            .get(&SchemaId(SCHEMA.into()))
            .ok_or_else(|| invalid("missing resource usage schema"))?;
        let payload = ResourceUsagePayload {
            scope: usage.scope.payload_scope(),
            context_tokens: usage.context_tokens,
            model_calls: usage.model_calls,
            wall_clock_ms: usage.wall_clock_ms,
            operations: usage.operations,
            cost_micros: usage.cost_micros,
            peak_ram_bytes: usage.peak_ram_bytes,
            peak_vram_bytes: usage.peak_vram_bytes,
            samples: usage.samples,
        };
        let artifact_id = usage.scope.artifact_id();
        let version = usage.version;
        let mut parents = Vec::new();
        if let Some(previous) = previous {
            parents.push(previous.0.clone());
        }
        let artifact = Artifact {
            artifact_id: artifact_id.clone(),
            version_id: VersionId(format!("{}:v{version}", artifact_id.0)),
            version,
            artifact_type: schema.artifact_type.clone(),
            schema_id: schema.id.clone(),
            schema_version: schema.version,
            created_at: self.clock.now_rfc3339(),
            created_by: Actor {
                actor_type: ActorType::System,
                id: PUBLISHER.into(),
            },
            source: Source {
                kind: SourceKind::Internal,
                reference: usage.scope.subject().0,
            },
            trust: Trust {
                level: TrustLevel::High,
                source_class: SourceClass::System,
            },
            stream_key: usage.scope.subject().0,
            subject: Some(usage.scope.subject()),
            tags: vec![format!("scope:{}", usage.scope.kind.as_str())],
            payload: serde_json::to_value(payload).map_err(|error| invalid(error.to_string()))?,
            provenance: Some(Provenance {
                parents,
                rules_applied: vec!["runtime.resources".into()],
                models_used: vec![],
                transform: Some("runtime.resources".into()),
            }),
            security: SecurityProfile::declared(Classification::Internal),
        };
        validate_artifact(&artifact, self.schemas)
            .map_err(|error| invalid(format!("invalid resource usage artifact: {error:?}")))?;
        Ok(artifact)
    }
}

/// Gespeicherter Payload des kumulierten Verbrauchs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ResourceUsagePayload {
    scope: ResourceScope,
    context_tokens: u64,
    model_calls: u64,
    wall_clock_ms: u64,
    operations: u64,
    cost_micros: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    peak_ram_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    peak_vram_bytes: Option<u64>,
    samples: u64,
}

/// Addiert eine Probe auf den bisherigen Stand.
///
/// Die Spitzenwerte wachsen nur. Ein gemeldeter Wert ist eine Messung, keine
/// Zusage: Ein kleinerer späterer Wert löscht eine bereits beobachtete Spitze
/// nicht.
fn accumulate(base: Option<&ResourceUsage>, sample: &ResourceSample) -> ResourceUsage {
    let mut usage = match base {
        Some(base) => base.clone(),
        None => ResourceUsage {
            scope: sample.scope.clone(),
            context_tokens: 0,
            model_calls: 0,
            wall_clock_ms: 0,
            operations: 0,
            cost_micros: 0,
            peak_ram_bytes: None,
            peak_vram_bytes: None,
            samples: 0,
            version: 0,
            version_id: VersionId(String::new()),
        },
    };
    usage.context_tokens = usage.context_tokens.saturating_add(sample.context_tokens);
    usage.model_calls = usage.model_calls.saturating_add(sample.model_calls);
    usage.wall_clock_ms = usage.wall_clock_ms.saturating_add(sample.wall_clock_ms);
    usage.operations = usage.operations.saturating_add(sample.operations);
    usage.cost_micros = usage.cost_micros.saturating_add(sample.cost_micros);
    usage.peak_ram_bytes = max_option(usage.peak_ram_bytes, sample.ram_bytes);
    usage.peak_vram_bytes = max_option(usage.peak_vram_bytes, sample.vram_bytes);
    usage.samples = usage.samples.saturating_add(1);
    usage.version = base.map_or(1, |base| base.version + 1);
    usage
}

/// Wertet einen Stand gegen ein Budget aus.
fn evaluate(usage: Option<&ResourceUsage>, budget: &WorkBudget) -> BudgetVerdict {
    let used = |value: Option<u64>| value.unwrap_or(0);
    let tokens = used(usage.map(|usage| usage.context_tokens));
    let calls = used(usage.map(|usage| usage.model_calls));
    let wall_clock = used(usage.map(|usage| usage.wall_clock_ms));
    let cost = used(usage.map(|usage| usage.cost_micros));

    let dimensions = [
        (BudgetDimension::ContextTokens, budget.max_tokens, tokens),
        (
            BudgetDimension::ModelCalls,
            u64::from(budget.max_model_calls),
            calls,
        ),
        (
            BudgetDimension::WallClock,
            budget.max_wall_clock_ms,
            wall_clock,
        ),
        (BudgetDimension::Cost, budget.max_cost_micros, cost),
    ];
    for (dimension, limit, used) in dimensions {
        // Eine Grenze von null nennt keine eigene Beschränkung.
        if limit > 0 && used > limit {
            return BudgetVerdict::Exceeded {
                dimension,
                limit,
                used,
            };
        }
    }
    BudgetVerdict::Within {
        remaining: BudgetRemaining {
            context_tokens: remaining(budget.max_tokens, tokens),
            model_calls: remaining(u64::from(budget.max_model_calls), calls),
            wall_clock_ms: remaining(budget.max_wall_clock_ms, wall_clock),
            cost_micros: remaining(budget.max_cost_micros, cost),
        },
    }
}

/// Restliche Reserve einer Dimension; `None` bei fehlender eigener Grenze.
fn remaining(limit: u64, used: u64) -> Option<u64> {
    if limit == 0 {
        None
    } else {
        Some(limit.saturating_sub(used))
    }
}

/// Behält den größeren der beiden Werte.
fn max_option(current: Option<u64>, reported: Option<u64>) -> Option<u64> {
    match (current, reported) {
        (Some(current), Some(reported)) => Some(current.max(reported)),
        (Some(current), None) => Some(current),
        (None, reported) => reported,
    }
}

/// Prüft ein Freitextfeld der Meldung.
fn check_text(field: &str, value: &str, max: usize) -> Result<(), ResourceError> {
    if value.trim().is_empty() || value.len() > max || value.chars().any(char::is_control) {
        return Err(invalid(format!(
            "{field} is empty, too long, or has control characters"
        )));
    }
    Ok(())
}
