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
pub const SCHEMA: &str = "arcs.resource_usage.v2";
/// Früherer Vertrag mit Summen ohne Beobachtungszähler.
pub const SCHEMA_V1: &str = "arcs.resource_usage.v1";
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

/// Explizit beobachtete Dimensionen einer Probe, auch bei einem Wert von null.
/// Positive Zuwächse sind bereits durch das Zahlenfeld der Probe belegt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ResourceObservations {
    pub context_tokens: bool,
    pub wall_clock_ms: bool,
    pub cost_micros: bool,
}

/// Zahl der Proben, in denen die jeweilige Dimension gemeldet wurde.
/// Bei v1-Proben ist die Abdeckung unbekannt, auch bei positiven Summen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceCoverage {
    pub context_tokens: u64,
    pub wall_clock_ms: u64,
    pub cost_micros: u64,
    pub legacy_samples: u64,
}

/// Kumulierter Verbrauch eines Geltungsbereichs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "ResourceUsageWire")]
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
    pub coverage: ResourceCoverage,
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
    /// Für eine begrenzte Dimension fehlen Messwerte. Die bekannten Summen
    /// belegen bisher keine Überschreitung.
    Incomplete {
        dimension: BudgetDimension,
        reported_samples: u64,
        samples: u64,
    },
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
    expected: Vec<(SubjectId, SchemaId, Option<VersionId>)>,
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
        self.record_observed(sample, ResourceObservations::default())
    }

    /// Nimmt auch explizit beobachtete Nullwerte in die Abdeckung auf.
    pub fn record_observed(
        &self,
        sample: &ResourceSample,
        observed: ResourceObservations,
    ) -> Result<ResourceUsage, ResourceError> {
        self.validate_sample(sample)?;
        self.retry(&sample.scope, || {
            let pending = self.prepare(sample, observed)?;
            self.store.append_current_compared(
                &[pending.artifact],
                self.schemas,
                &pending.expected,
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
        self.record_task_and_service_observed(sample, service, ResourceObservations::default())
    }

    /// Bucht dieselbe Beobachtungsabdeckung atomar auf Aufgabe und Dienst.
    pub fn record_task_and_service_observed(
        &self,
        sample: &ResourceSample,
        service: &ResourceScope,
        observed: ResourceObservations,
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
            let mut task = self.prepare(sample, observed)?;
            let service = self.prepare(&service_sample, observed)?;
            task.expected.extend(service.expected);
            self.store.append_current_compared(
                &[task.artifact, service.artifact],
                self.schemas,
                &task.expected,
            )?;
            Ok((task.usage, service.usage))
        })
    }

    fn prepare(
        &self,
        sample: &ResourceSample,
        observed: ResourceObservations,
    ) -> Result<PendingUsage, ResourceError> {
        let subject = sample.scope.subject();
        let current = Self::current_artifact(self.store, &sample.scope)?;
        let mut expected = vec![(subject.clone(), SchemaId(SCHEMA.into()), None)];
        match &current {
            Some(artifact) if artifact.schema_id.0 == SCHEMA => {
                expected[0].2 = Some(artifact.version_id.clone());
            }
            // Auch zwischen Lesen und erstem v2-Schreiben kann v1 noch fortgeschrieben werden.
            legacy => expected.push((
                subject,
                SchemaId(SCHEMA_V1.into()),
                legacy.as_ref().map(|a| a.version_id.clone()),
            )),
        }
        let base = current
            .as_ref()
            .map(|artifact| Self::parse(artifact, &sample.scope))
            .transpose()?;
        if base
            .as_ref()
            .is_some_and(|usage| usage.samples == u64::MAX || usage.version == u64::MAX)
        {
            return Err(invalid("resource usage counter exhausted"));
        }
        let mut usage = accumulate(base.as_ref(), sample, observed);
        let artifact = self.build(&usage, current.as_ref())?;
        usage.version_id = artifact.version_id.clone();
        Ok(PendingUsage {
            usage,
            artifact,
            expected,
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
        Self::current_artifact(self.store, scope)?
            .map(|artifact| Self::parse(&artifact, scope))
            .transpose()
    }

    /// Liest den aktuellen Stand. Ein vorhandener v2-Beleg hat stets Vorrang,
    /// auch wenn der Leser ihn später wegen seiner Schutzstufe oder Identität verwirft.
    pub fn current_artifact(
        store: &SqliteArtifactStore,
        scope: &ResourceScope,
    ) -> Result<Option<Artifact>, StoreError> {
        let subject = scope.subject();
        match store.current(&subject, &SchemaId(SCHEMA.into()))? {
            Some(current) => Ok(Some(current)),
            None => store.current(&subject, &SchemaId(SCHEMA_V1.into())),
        }
    }

    /// Liest die vollständige Historie eines Geltungsbereichs.
    pub fn history(&self, scope: &ResourceScope) -> Result<Vec<ResourceUsage>, ResourceError> {
        let subject = scope.subject();
        let newer = self.store.history(&subject, &SchemaId(SCHEMA.into()))?;
        self.store
            .history(&subject, &SchemaId(SCHEMA_V1.into()))?
            .iter()
            .chain(&newer)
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
        if !matches!(
            (artifact.schema_id.0.as_str(), artifact.schema_version),
            (SCHEMA, 2) | (SCHEMA_V1, 1)
        ) || artifact.artifact_type != "resource_usage"
            || artifact.created_by.actor_type != ActorType::System
            || artifact.created_by.id != PUBLISHER
            || artifact.source.kind != SourceKind::Internal
            || artifact.trust.level != TrustLevel::High
            || artifact.trust.source_class != SourceClass::System
        {
            return Err(invalid("untrusted resource usage"));
        }
        let payload: ResourceUsagePayload = serde_json::from_value(artifact.payload.clone())
            .map_err(|error| invalid(format!("resource usage payload: {error}")))?;
        if (artifact.schema_id.0 == SCHEMA) != payload.coverage.is_some() {
            return Err(invalid("resource usage coverage does not match schema"));
        }
        let subject = scope.subject();
        if payload.scope != scope.payload_scope()
            || artifact.artifact_id != scope.artifact_id()
            || artifact.version_id.0 != format!("{}:v{}", artifact.artifact_id.0, artifact.version)
            || artifact.subject.as_ref() != Some(&subject)
            || artifact.source.reference != subject.0
            || artifact.stream_key != subject.0
        {
            return Err(invalid("resource usage identity changed"));
        }
        let mut usage = payload
            .into_usage(artifact.version, artifact.version_id.clone())
            .map_err(invalid)?;
        usage.scope = scope.clone();
        Ok(usage)
    }

    fn build(
        &self,
        usage: &ResourceUsage,
        previous: Option<&Artifact>,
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
            coverage: Some(usage.coverage),
        };
        let artifact_id = usage.scope.artifact_id();
        let version = usage.version;
        let mut parents = Vec::new();
        let mut security = SecurityProfile::declared(Classification::Internal);
        if let Some(previous) = previous {
            parents.push(previous.version_id.0.clone());
            security = SecurityProfile {
                declared: Some(
                    previous
                        .security
                        .effective()
                        .strongest(Classification::Internal),
                ),
                // Eine etwaige Herabstufung gilt nur für die belegte frühere Version.
                declassified_from: None,
                declassification_reason: None,
                ..previous.security.clone()
            };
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
            security,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    coverage: Option<ResourceCoverage>,
}

// Das öffentliche Berichtformat führt Version und Kennung neben den Nutzdaten.
// Alte serialisierte Berichte tragen dieselbe Unsicherheit wie v1-Artefakte.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ResourceUsageWire {
    version: u64,
    version_id: VersionId,
    #[serde(flatten)]
    payload: ResourceUsagePayload,
}

impl TryFrom<ResourceUsageWire> for ResourceUsage {
    type Error = &'static str;

    fn try_from(record: ResourceUsageWire) -> Result<Self, Self::Error> {
        record.payload.into_usage(record.version, record.version_id)
    }
}

impl ResourceUsagePayload {
    fn into_usage(
        self,
        version: u64,
        version_id: VersionId,
    ) -> Result<ResourceUsage, &'static str> {
        let coverage = self.coverage.unwrap_or(ResourceCoverage {
            legacy_samples: self.samples,
            ..ResourceCoverage::default()
        });
        let tracked = self
            .samples
            .checked_sub(coverage.legacy_samples)
            .ok_or("invalid legacy sample count")?;
        for (count, total) in [
            (coverage.context_tokens, self.context_tokens),
            (coverage.wall_clock_ms, self.wall_clock_ms),
            (coverage.cost_micros, self.cost_micros),
        ] {
            if count > tracked {
                return Err("resource observation count exceeds tracked samples");
            }
            if total > 0 && count == 0 && coverage.legacy_samples == 0 {
                return Err("positive resource total without observations");
            }
        }
        Ok(ResourceUsage {
            scope: self.scope,
            context_tokens: self.context_tokens,
            model_calls: self.model_calls,
            wall_clock_ms: self.wall_clock_ms,
            operations: self.operations,
            cost_micros: self.cost_micros,
            peak_ram_bytes: self.peak_ram_bytes,
            peak_vram_bytes: self.peak_vram_bytes,
            samples: self.samples,
            coverage,
            version,
            version_id,
        })
    }
}

/// Addiert eine Probe auf den bisherigen Stand.
///
/// Die Spitzenwerte wachsen nur. Ein gemeldeter Wert ist eine Messung, keine
/// Zusage: Ein kleinerer späterer Wert löscht eine bereits beobachtete Spitze
/// nicht.
fn accumulate(
    base: Option<&ResourceUsage>,
    sample: &ResourceSample,
    observed: ResourceObservations,
) -> ResourceUsage {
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
            coverage: ResourceCoverage::default(),
            version: 0,
            version_id: VersionId(String::new()),
        },
    };
    usage.context_tokens = usage.context_tokens.saturating_add(sample.context_tokens);
    usage.model_calls = usage.model_calls.saturating_add(sample.model_calls);
    usage.wall_clock_ms = usage.wall_clock_ms.saturating_add(sample.wall_clock_ms);
    usage.operations = usage.operations.saturating_add(sample.operations);
    usage.cost_micros = usage.cost_micros.saturating_add(sample.cost_micros);
    usage.coverage.context_tokens +=
        u64::from(observed.context_tokens || sample.context_tokens > 0);
    usage.coverage.wall_clock_ms += u64::from(observed.wall_clock_ms || sample.wall_clock_ms > 0);
    usage.coverage.cost_micros += u64::from(observed.cost_micros || sample.cost_micros > 0);
    usage.peak_ram_bytes = max_option(usage.peak_ram_bytes, sample.ram_bytes);
    usage.peak_vram_bytes = max_option(usage.peak_vram_bytes, sample.vram_bytes);
    usage.samples = usage.samples.saturating_add(1);
    usage.version = base.map_or(1, |base| base.version + 1);
    usage
}

/// Wertet einen Stand gegen ein Budget aus.
fn evaluate(usage: Option<&ResourceUsage>, budget: &WorkBudget) -> BudgetVerdict {
    let tokens = usage.map_or(0, |usage| usage.context_tokens);
    let calls = usage.map_or(0, |usage| usage.model_calls);
    let wall_clock = usage.map_or(0, |usage| usage.wall_clock_ms);
    let cost = usage.map_or(0, |usage| usage.cost_micros);
    let samples = usage.map_or(0, |usage| usage.samples);
    let coverage = usage.map(|usage| usage.coverage).unwrap_or_default();

    let dimensions = [
        (
            BudgetDimension::ContextTokens,
            budget.max_tokens,
            tokens,
            coverage.context_tokens,
        ),
        (
            BudgetDimension::ModelCalls,
            u64::from(budget.max_model_calls),
            calls,
            samples,
        ),
        (
            BudgetDimension::WallClock,
            budget.max_wall_clock_ms,
            wall_clock,
            coverage.wall_clock_ms,
        ),
        (
            BudgetDimension::Cost,
            budget.max_cost_micros,
            cost,
            coverage.cost_micros,
        ),
    ];
    for (dimension, limit, used, _) in dimensions {
        if limit > 0 && used > limit {
            return BudgetVerdict::Exceeded {
                dimension,
                limit,
                used,
            };
        }
    }
    // Eine belegte Überschreitung hat Vorrang vor fehlenden Angaben in
    // anderen Dimensionen. Nur vollständig gemessene Grenzen ergeben Within.
    for (dimension, limit, _, reported_samples) in dimensions {
        if limit > 0 && reported_samples < samples {
            return BudgetVerdict::Incomplete {
                dimension,
                reported_samples,
                samples,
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
