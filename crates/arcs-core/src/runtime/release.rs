//! Autorisiertes Freigeben von Arbeitsständen über Bereichsgrenzen.
//!
//! ARCS hat ein gemeinsames Gedächtnis. Das gemeinsame Gedächtnis ist aber
//! kein gemeinsamer Lesezugriff: Persönliche Assistenz, Unternehmensarbeit
//! und Forschung greifen auf denselben Bestand zu und brauchen trotzdem
//! unterschiedliche Sichten.
//!
//! Dieser Dienst beantwortet genau diese Frage: Was darf ein Fragender sehen?
//! Die Antwort entsteht aus vier Regeln, die alle als Daten vorliegen:
//!
//! 1. **Authority.** Der Scope des Fragenden muss den Scope der Tätigkeit
//!    umfassen. Ein Blick auf fremde Arbeit ist eine Ausnahme, kein Default.
//! 2. **Schutzstufe.** Die wirksame Stufe der Tätigkeit muss unter der
//!    Obergrenze des Fragenden liegen.
//! 3. **Zweck.** Eine Tätigkeit, die nur für einen Zweck verarbeitet werden
//!    darf, wird für einen anderen Zweck nicht freigegeben. Wie die
//!    Schutzstufe wird der Zweck von den Quellen der Tätigkeit geerbt.
//! 4. **Herkunft.** Der Kontext erbt die Stufe seiner Quellen; eine
//!    Herabstufung ohne Beleg bleibt abgelehnt.
//!
//! Was freigegeben wurde, wird als Beleg abgelegt (`arcs.information_release.v2`).
//! Der Beleg nennt die Regeln, den Zweck und die freigegebenen Verweise. Er
//! nennt keine Nutzdaten: Der Dienst gibt Zustände und Verweise frei, nicht
//! Inhalte.
//!
//! Der Dienst erfindet keine Fortschrittswerte. Jede Angabe stammt aus dem
//! gespeicherten Zustand. Was nicht belegt ist, wird als laufende Arbeit, als
//! Schätzung oder als offene Entscheidung ausgewiesen.

mod evidence;

#[cfg(test)]
mod tests;

use crate::core::security::{Classification, SecurityProfile};
use crate::core::{
    Actor, ActorType, Artifact, ArtifactId, Clock, Provenance, SchemaId, SchemaRegistry, Source,
    SourceKind, SubjectId, Trust, TrustLevel, VersionId,
};
use crate::runtime::resources::{ResourceMeter, ResourceScope, ResourceUsage};
use crate::runtime::work_context::{
    AuthorityScope, ContextOperation, OperationState, WorkContext, WorkContextService,
    WorkContextState,
};
use crate::store::{SqliteArtifactStore, StoreError};
use serde::{Deserialize, Serialize};

/// Vertrag des Freigabebelegs.
pub const SCHEMA: &str = "arcs.information_release.v2";
/// Früherer Freigabebeleg ohne Angaben zur Messabdeckung.
pub const SCHEMA_V1: &str = "arcs.information_release.v1";
/// Erzeuger des Freigabebelegs.
pub const PUBLISHER: &str = "arcs.runtime.release";

/// Obergrenze der freigegebenen Einträge je Anfrage.
pub const MAX_RELEASE_ENTRIES: usize = 256;
/// Obergrenze des Textes einer Anfrage.
pub const MAX_RELEASE_TEXT_BYTES: usize = 256;

/// Die Art des freigegebenen Arbeitsstands.
///
/// Die Art beantwortet die Frage „was weiß der Fragende?“. Sie trennt
/// belegte Ergebnisse von laufender Arbeit, von Schätzungen, von blockierten
/// Aufgaben und von offenen Entscheidungen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReleaseStatus {
    /// Belegtes Ergebnis: Die Tätigkeit ist abgeschlossen und das Ergebnis
    /// trägt einen Prüfbericht oder eine Freigabe.
    Evidenced,
    /// Laufende Arbeit.
    Running,
    /// Wartet auf eine Bedingung; es läuft keine Modellinstanz.
    Waiting,
    /// Blockiert: Die Arbeit kann nicht weitergehen.
    Blocked,
    /// Offene Entscheidung: Das Ergebnis ist da, die Freigabe steht aus.
    OpenDecision,
    /// Schätzung: Eine gemessene Größe, kein Beleg für Fortschritt.
    Estimate,
}

impl ReleaseStatus {
    /// Stabile Kurzbezeichnung für Protokolle und Berichte.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Evidenced => "evidenced",
            Self::Running => "running",
            Self::Waiting => "waiting",
            Self::Blocked => "blocked",
            Self::OpenDecision => "open_decision",
            Self::Estimate => "estimate",
        }
    }
}

/// Die Berechtigung des Fragenden.
///
/// Die Berechtigung wird als Daten übergeben. Sie wird nicht aus dem Namen
/// einer Rolle abgeleitet und nicht im Core fest verdrahtet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReleaseAuthority {
    /// Wer fragt.
    pub requester: String,
    /// Der Authority-Scope des Fragenden.
    pub scope: AuthorityScope,
    /// Höchste Schutzstufe, die offengelegt werden darf.
    pub max_classification: Classification,
}

/// Die Anfrage nach einer Freigabe.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReleaseQuery {
    /// Wer fragt und was er sehen darf.
    pub authority: ReleaseAuthority,
    /// Der Zweck, zu dem die Information verarbeitet wird.
    ///
    /// Der Zweck ist Teil der Freigabe: Er wird im Beleg festgehalten und
    /// begrenzt, welche Artefakte freigegeben werden können.
    pub purpose: String,
    /// Optionale Eingrenzung auf eine Runtime.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_id: Option<String>,
    /// Höchstzahl der freigegebenen Einträge.
    #[serde(default = "default_limit")]
    pub limit: usize,
}

impl ReleaseQuery {
    fn allows(&self, security: &SecurityProfile) -> bool {
        security
            .effective()
            .allows(self.authority.max_classification)
            && security
                .purpose
                .as_ref()
                .is_none_or(|purpose| purpose == &self.purpose)
    }
}

fn default_limit() -> usize {
    64
}

/// Eine freigegebene Operation einer Tätigkeit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReleasedOperation {
    pub operation_id: String,
    pub kind: String,
    pub state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version_id: Option<String>,
}

/// Ein freigegebener Arbeitsstand.
///
/// Der Eintrag nennt Zustand und Verweise, keine Inhalte. Der Bezug auf das
/// Ergebnis bleibt, damit der Fragende selbst nachsehen kann, was die
/// Aussage trägt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReleasedEntry {
    /// Kennung des Arbeitskontexts.
    pub context_id: String,
    /// Nummer der Tätigkeit.
    pub task_sequence: u64,
    /// Route, die die Tätigkeit bearbeitet.
    pub route_id: String,
    /// Ziel, an dem die Tätigkeit arbeitet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal_id: Option<String>,
    /// Zustand der Tätigkeit.
    pub state: String,
    /// Epistemische Art des Eintrags.
    pub status: ReleaseStatus,
    /// Wirksame Schutzstufe.
    pub classification: Classification,
    /// Grund für einen Warte- oder Blockadezustand.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// Version des Arbeitskontexts, aus der der Eintrag stammt.
    pub context_version: String,
    /// Gebundene Artefaktversionen.
    pub artifact_versions: Vec<String>,
    /// Gebundene Operationen.
    pub operations: Vec<ReleasedOperation>,
}

/// Anzahl der für jede freigegebene Größe gemeldeten Proben.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReleasedCoverage {
    /// Zahl aller Proben einschließlich älterer Proben.
    pub samples: u64,
    pub context_tokens: u64,
    pub wall_clock_ms: u64,
    pub cost_micros: u64,
    /// Ältere Proben ohne dokumentierte Abdeckung der Einzelwerte.
    pub legacy_samples: u64,
}

/// Eine freigegebene Verbrauchsmessung.
///
/// Die Messung ist eine Schätzung der Größe, kein Beleg für Fortschritt. Sie
/// steht deshalb in einem eigenen Feld und wird nie als Ergebnis geführt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReleasedEstimate {
    /// Geltungsbereich der Messung.
    pub scope: String,
    /// Verbrauchte Kontexttoken.
    pub context_tokens: u64,
    /// Ausgeführte Modellaufrufe.
    pub model_calls: u64,
    /// Verbrauchte Laufzeit in Millisekunden.
    pub wall_clock_ms: u64,
    /// Anfallende Kosten in Mikroeinheiten.
    pub cost_micros: u64,
    /// Freigabebelege vor V2 enthalten keine Angabe zur Messabdeckung.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coverage: Option<ReleasedCoverage>,
}

/// Die freigegebene Sicht.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InformationRelease {
    /// Beleg der Freigabe.
    pub receipt_version_id: VersionId,
    /// Wer gefragt hat.
    pub requester: String,
    /// Zweck der Anfrage.
    pub purpose: String,
    /// Angewandte Obergrenze der Schutzstufe.
    pub max_classification: Classification,
    /// Freigegebene Arbeitsstände.
    pub entries: Vec<ReleasedEntry>,
    /// Freigegebene Verbrauchsmessungen.
    pub estimates: Vec<ReleasedEstimate>,
}

impl InformationRelease {
    /// Zählt die freigegebenen Einträge je epistemischer Art.
    pub fn count(&self, status: ReleaseStatus) -> usize {
        self.entries
            .iter()
            .filter(|entry| entry.status == status)
            .count()
    }
}

/// Fehler bei der Freigabe.
#[derive(Debug)]
pub enum ReleaseError {
    /// Die Anfrage ist unvollständig oder zu groß.
    Invalid(String),
    /// Der Store hat die Freigabe nicht angenommen.
    Store(StoreError),
    /// Ein Arbeitskontext ließ sich nicht lesen.
    Context(crate::runtime::work_context::WorkContextError),
    /// Der Vertrag des Freigabebelegs fehlt.
    MissingSchema,
}

impl From<StoreError> for ReleaseError {
    fn from(error: StoreError) -> Self {
        Self::Store(error)
    }
}

/// Dienst für autorisierte Sichten auf das gemeinsame Gedächtnis.
pub struct ReleaseService<'a> {
    schemas: &'a SchemaRegistry,
    store: &'a SqliteArtifactStore,
    clock: &'a dyn Clock,
}

impl<'a> ReleaseService<'a> {
    /// Erzeugt den Dienst.
    pub fn new(
        schemas: &'a SchemaRegistry,
        store: &'a SqliteArtifactStore,
        clock: &'a dyn Clock,
    ) -> Self {
        Self {
            schemas,
            store,
            clock,
        }
    }

    /// Beantwortet eine Anfrage und legt den Beleg ab.
    ///
    /// Der Beleg entsteht auch dann, wenn nichts freigegeben wurde: Eine
    /// abgewiesene Freigabe ist ein Vorgang, der nachvollziehbar bleiben muss.
    pub fn release(&mut self, query: &ReleaseQuery) -> Result<InformationRelease, ReleaseError> {
        self.validate(query)?;
        let contexts = self.contexts(query)?;
        let mut entries = Vec::new();
        let mut estimates = Vec::new();
        let mut additional_sources = Vec::new();
        for context in contexts {
            let scope = ResourceScope::runtime_task(&context.runtime_id, context.task_sequence);
            let source_count = context.artifact_versions.len();
            let operation_count = context.operations.len();
            let Some(entry) = self.entry(context, query, &mut additional_sources)? else {
                continue;
            };
            // Der Zähler umfasst die ganze Aufgabe, einschließlich ausgeblendeter Arbeit.
            if entry.artifact_versions.len() == source_count
                && entry.operations.len() == operation_count
                && let Some(estimate) =
                    self.estimate(&scope, &entry, query, &mut additional_sources)?
            {
                estimates.push(estimate);
            }
            entries.push(entry);
            if entries.len() >= query.limit {
                break;
            }
        }
        let receipt = self.persist(query, &entries, &estimates, &additional_sources)?;
        Ok(InformationRelease {
            receipt_version_id: receipt,
            requester: query.authority.requester.clone(),
            purpose: query.purpose.clone(),
            max_classification: query.authority.max_classification,
            entries,
            estimates,
        })
    }

    /// Prüft die Anfrage.
    fn validate(&self, query: &ReleaseQuery) -> Result<(), ReleaseError> {
        check_text("requester", &query.authority.requester)?;
        check_text("purpose", &query.purpose)?;
        check_text("role_id", &query.authority.scope.role_id)?;
        if let Some(runtime_id) = &query.runtime_id {
            check_text("runtime_id", runtime_id)?;
        }
        if query.limit == 0 || query.limit > MAX_RELEASE_ENTRIES {
            return Err(ReleaseError::Invalid(
                "the release limit must be within 1..=256".into(),
            ));
        }
        Ok(())
    }

    /// Liest die Arbeitskontexte im Geltungsbereich der Anfrage.
    fn contexts(&self, query: &ReleaseQuery) -> Result<Vec<WorkContext>, ReleaseError> {
        let artifacts = self
            .store
            .current_by_schema(&SchemaId(crate::runtime::work_context::SCHEMA.into()))
            .map_err(ReleaseError::Store)?;
        let service = WorkContextService::new(self.store, self.schemas, self.clock);
        let mut contexts = Vec::new();
        for artifact in artifacts {
            let context = service
                .parse_current(&artifact)
                .map_err(ReleaseError::Context)?;
            if let Some(runtime_id) = &query.runtime_id
                && &context.runtime_id != runtime_id
            {
                continue;
            }
            if query.allows(&artifact.security) && query.authority.scope.covers(&context.authority)
            {
                contexts.push(context);
            }
        }
        // Die Reihenfolge ist deterministisch: Ohne sie wäre der Beleg je
        // Anfrage nicht vergleichbar.
        contexts.sort_by(|left, right| {
            left.runtime_id
                .cmp(&right.runtime_id)
                .then(left.task_sequence.cmp(&right.task_sequence))
        });
        Ok(contexts)
    }

    /// Prüft einen Arbeitskontext gegen die Regeln der Anfrage.
    ///
    /// `None` bedeutet: Der Eintrag wird nicht offengelegt. Es wird kein
    /// Grund genannt und kein Platzhalter erzeugt: Ein nicht freigegebener
    /// Eintrag erscheint nicht in der Antwort.
    fn entry(
        &self,
        mut context: WorkContext,
        query: &ReleaseQuery,
        additional_sources: &mut Vec<(VersionId, Classification)>,
    ) -> Result<Option<ReleasedEntry>, ReleaseError> {
        if !self.project_references(&mut context, query)? {
            return Ok(None);
        }
        let (status, detail, classification) = self.status(&context, query, additional_sources)?;
        Ok(Some(ReleasedEntry {
            context_id: context.context_id.clone(),
            context_version: context.version_id.0.clone(),
            task_sequence: context.task_sequence,
            route_id: context.route_id.clone(),
            goal_id: context.goal_id.clone(),
            state: context.state.as_str().to_owned(),
            status,
            classification,
            detail,
            artifact_versions: context
                .artifact_versions
                .into_iter()
                .map(|version| version.0)
                .collect(),
            operations: context.operations.iter().map(released_operation).collect(),
        }))
    }

    /// Bestimmt die epistemische Art eines Arbeitsstands.
    ///
    /// Ein abgeschlossener Stand ist erst dann ein belegtes Ergebnis, wenn
    /// das Ergebnis einen Prüfbericht oder eine Freigabe trägt. Sonst bleibt
    /// die Entscheidung offen – und wird als solche ausgewiesen.
    fn status(
        &self,
        context: &WorkContext,
        query: &ReleaseQuery,
        additional_sources: &mut Vec<(VersionId, Classification)>,
    ) -> Result<(ReleaseStatus, Option<String>, Classification), ReleaseError> {
        let (status, detail) = match context.state {
            WorkContextState::Waiting => {
                let detail = context
                    .waiting_for
                    .first()
                    .map(|wait| format!("{}: {}", wait.kind.as_str(), wait.reference));
                (ReleaseStatus::Waiting, detail)
            }
            WorkContextState::Failed => (
                ReleaseStatus::Blocked,
                Some("the activity failed".to_owned()),
            ),
            WorkContextState::ReadyForReview => (
                ReleaseStatus::OpenDecision,
                Some("the release is still outstanding".to_owned()),
            ),
            WorkContextState::Completed => {
                if let Some(evidence_class) = self.evidenced(context, query, additional_sources)? {
                    return Ok((
                        ReleaseStatus::Evidenced,
                        None,
                        context.classification.strongest(evidence_class),
                    ));
                }
                (
                    ReleaseStatus::OpenDecision,
                    Some("the result has no confirmed positive evidence".to_owned()),
                )
            }
            WorkContextState::Pending | WorkContextState::Running => (ReleaseStatus::Running, None),
            WorkContextState::Cancelled => (
                ReleaseStatus::Blocked,
                Some("the activity was cancelled".to_owned()),
            ),
        };
        Ok((status, detail, context.classification))
    }

    /// Beschränkt Quellen und Operationen vor der Auswertung des Zustands auf
    /// die freigegebene Sicht. Operationsergebnisse können unabhängig von
    /// den Eingabeartefakten gebunden sein, auch in älteren Arbeitskontexten.
    fn project_references(
        &self,
        context: &mut WorkContext,
        query: &ReleaseQuery,
    ) -> Result<bool, ReleaseError> {
        let versions: std::collections::HashSet<_> = context
            .artifact_versions
            .iter()
            .chain(
                context
                    .operations
                    .iter()
                    .filter_map(|operation| operation.version_id.as_ref()),
            )
            .cloned()
            .collect();
        let mut visible = std::collections::HashSet::new();
        let mut purpose_bound = false;
        let mut matching_source = false;
        for version in &versions {
            let Some(artifact) = self.store.get(version)? else {
                continue;
            };
            let bound = artifact.security.purpose.is_some();
            purpose_bound |= bound;
            if query.allows(&artifact.security) {
                matching_source |= bound;
                context.classification = context
                    .classification
                    .strongest(artifact.security.effective());
                visible.insert(version);
            }
        }
        if purpose_bound && !matching_source {
            return Ok(false);
        }
        context
            .artifact_versions
            .retain(|version| visible.contains(version));
        context.operations.retain(|operation| {
            operation
                .version_id
                .as_ref()
                .is_none_or(|version| visible.contains(version))
        });
        // Eine freie Wartebegründung kann den Namen eines ausgeblendeten
        // Ergebnisses oder einer ausgeblendeten Operation enthalten.
        if visible.len() < versions.len() {
            context.waiting_for.clear();
        }
        Ok(true)
    }

    /// Liest die Zähler genau der freigegebenen Tätigkeit.
    fn estimate(
        &self,
        scope: &ResourceScope,
        entry: &ReleasedEntry,
        query: &ReleaseQuery,
        additional_sources: &mut Vec<(VersionId, Classification)>,
    ) -> Result<Option<ReleasedEstimate>, ReleaseError> {
        let Some(artifact) = ResourceMeter::current_artifact(self.store, scope)? else {
            return Ok(None);
        };
        if !query.allows(&artifact.security) {
            return Ok(None);
        }
        let Ok(usage) = ResourceMeter::parse(&artifact, scope) else {
            return Ok(None);
        };
        additional_sources.push((artifact.version_id, artifact.security.effective()));
        Ok(Some(released_estimate(&entry.context_id, &usage)))
    }

    /// Legt den Beleg der Freigabe ab.
    fn persist(
        &mut self,
        query: &ReleaseQuery,
        entries: &[ReleasedEntry],
        estimates: &[ReleasedEstimate],
        additional_sources: &[(VersionId, Classification)],
    ) -> Result<VersionId, ReleaseError> {
        let schema = self
            .schemas
            .get(&SchemaId(SCHEMA.into()))
            .ok_or(ReleaseError::MissingSchema)?
            .clone();
        let payload = ReleasePayload {
            requester: query.authority.requester.clone(),
            purpose: query.purpose.clone(),
            runtime_id: query.runtime_id.clone(),
            role_id: query.authority.scope.role_id.clone(),
            capabilities: query.authority.scope.capabilities.clone(),
            permissions: query.authority.scope.permissions.clone(),
            max_classification: query.authority.max_classification,
            entries: entries.to_vec(),
            estimates: estimates.to_vec(),
        };
        // Der Beleg schützt sowohl die aktuelle Freigabe als auch die
        // ererbte Stufe seiner vorherigen Version.
        let classification = entries
            .iter()
            .map(|entry| entry.classification)
            .chain(
                additional_sources
                    .iter()
                    .map(|(_, classification)| *classification),
            )
            .reduce(|left, right| left.strongest(right))
            .unwrap_or(Classification::DEFAULT);
        let subject = SubjectId(format!(
            "information-release:{}:{}",
            digest(&query.authority.requester),
            digest(&query.purpose)
        ));
        // Die Identität des Belegs hängt nur an Fragendem und Zweck. Damit
        // entsteht je Anfrage eine eigene Version desselben Belegs, statt
        // bei jeder Frage ein neues Artefakt zu erzeugen.
        let artifact_id = ArtifactId(subject.0.clone());
        // Die Herkunft des Belegs sind die freigegebenen Arbeitsstände. Die
        // Schutzstufe des Belegs wird dadurch aus den Quellen geerbt und
        // nicht vom Fragenden behauptet.
        let mut seen = std::collections::HashSet::new();
        let parents: Vec<String> = entries
            .iter()
            .map(|entry| &entry.context_version)
            .chain(additional_sources.iter().map(|(version, _)| &version.0))
            .filter(|version| seen.insert(*version))
            .cloned()
            .collect();
        let mut artifact = Artifact {
            version_id: VersionId(format!("{}:v1", artifact_id.0)),
            artifact_id,
            version: 1,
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
                reference: subject.0.clone(),
            },
            trust: Trust {
                level: TrustLevel::High,
                source_class: crate::core::SourceClass::System,
            },
            stream_key: subject.0.clone(),
            subject: Some(subject.clone()),
            tags: vec![],
            payload: serde_json::to_value(&payload)
                .map_err(|error| ReleaseError::Invalid(error.to_string()))?,
            provenance: Some(Provenance {
                parents,
                rules_applied: vec!["runtime.information_release".into()],
                models_used: vec![],
                transform: Some("runtime.information_release".into()),
            }),
            security: SecurityProfile {
                purpose: Some(query.purpose.clone()),
                ..SecurityProfile::declared(classification)
            },
        };
        // Eine konkurrierende Anfrage desselben Empfängers kann denselben
        // Stand gelesen haben. Nur der Beleg wird dann neu versioniert.
        let legacy_schema = SchemaId(SCHEMA_V1.into());
        for _ in 0..8 {
            let current = self.store.current(&subject, &schema.id)?;
            let legacy = self.store.current(&subject, &legacy_schema)?;
            // Both schemas share one append-only artifact identity. Guard both
            // heads while assigning the next version and inheriting its label.
            if let Some(previous) = current
                .iter()
                .chain(&legacy)
                .max_by_key(|head| head.version)
            {
                artifact.version = previous.version + 1;
                artifact.version_id =
                    VersionId(format!("{}:v{}", artifact.artifact_id.0, artifact.version));
                artifact.security.declared =
                    Some(classification.strongest(previous.security.effective()));
            }
            let expected = [
                (
                    subject.clone(),
                    schema.id.clone(),
                    current.map(|record| record.version_id),
                ),
                (
                    subject.clone(),
                    legacy_schema.clone(),
                    legacy.map(|record| record.version_id),
                ),
            ];
            match self.store.append_current_compared(
                std::slice::from_ref(&artifact),
                self.schemas,
                &expected,
            ) {
                Ok(()) => return Ok(artifact.version_id),
                Err(StoreError::IdempotencyConflict) => continue,
                Err(error) => return Err(ReleaseError::Store(error)),
            }
        }
        Err(ReleaseError::Store(StoreError::IdempotencyConflict))
    }
}

/// Der Inhalt des Freigabebelegs.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReleasePayload {
    requester: String,
    purpose: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    runtime_id: Option<String>,
    role_id: String,
    capabilities: Vec<String>,
    permissions: Vec<String>,
    max_classification: Classification,
    entries: Vec<ReleasedEntry>,
    estimates: Vec<ReleasedEstimate>,
}

/// Überführt eine gebundene Operation in ihre freigegebene Form.
fn released_operation(operation: &ContextOperation) -> ReleasedOperation {
    ReleasedOperation {
        operation_id: operation.operation_id.clone(),
        kind: operation.kind.clone(),
        state: operation.state.as_str().to_owned(),
        version_id: operation
            .version_id
            .as_ref()
            .map(|version| version.0.clone()),
    }
}

/// Überführt eine Verbrauchsmessung in ihre freigegebene Form.
fn released_estimate(context_id: &str, usage: &ResourceUsage) -> ReleasedEstimate {
    ReleasedEstimate {
        scope: format!("task:{context_id}"),
        context_tokens: usage.context_tokens,
        model_calls: usage.model_calls,
        wall_clock_ms: usage.wall_clock_ms,
        cost_micros: usage.cost_micros,
        coverage: Some(ReleasedCoverage {
            samples: usage.samples,
            context_tokens: usage.coverage.context_tokens,
            wall_clock_ms: usage.coverage.wall_clock_ms,
            cost_micros: usage.coverage.cost_micros,
            legacy_samples: usage.coverage.legacy_samples,
        }),
    }
}

/// Prüft ein Freitextfeld.
fn check_text(field: &str, value: &str) -> Result<(), ReleaseError> {
    if value.trim().is_empty() {
        return Err(ReleaseError::Invalid(format!("{field} must not be empty")));
    }
    if value.len() > MAX_RELEASE_TEXT_BYTES {
        return Err(ReleaseError::Invalid(format!("{field} is too long")));
    }
    if value.chars().any(char::is_control) {
        return Err(ReleaseError::Invalid(format!(
            "{field} contains control characters"
        )));
    }
    Ok(())
}

/// Leitet eine stabile Kennung aus beliebigem Text ab.
///
/// Die Kennung trägt nur den Digest: Der Klartext von Fragendem oder Zweck
/// steht nicht im Subject des Belegs und wird damit nicht in den
/// Artefaktbestand geschrieben.
fn digest(value: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in value.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")
}
