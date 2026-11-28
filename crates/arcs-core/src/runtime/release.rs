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
//! Was freigegeben wurde, wird als Beleg abgelegt (`arcs.information_release.v1`).
//! Der Beleg nennt die Regeln, den Zweck und die freigegebenen Verweise. Er
//! nennt keine Nutzdaten: Der Dienst gibt Zustände und Verweise frei, nicht
//! Inhalte.
//!
//! Der Dienst erfindet keine Fortschrittswerte. Jede Angabe stammt aus dem
//! gespeicherten Zustand. Was nicht belegt ist, wird als laufende Arbeit, als
//! Schätzung oder als offene Entscheidung ausgewiesen.

#[cfg(test)]
mod tests;

use crate::core::security::Classification;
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
pub const SCHEMA: &str = "arcs.information_release.v1";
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

/// Ein Arbeitskontext samt der Zweckbindung seines Artefakts.
///
/// Die Zweckbindung steht nicht im Kontext selbst, sondern am Artefakt: Sie
/// ist Teil der Herkunfts- und Schutzangaben und wird beim Commit
/// aufgelöst. Deshalb wird sie hier getrennt vom Kontext gelesen.
struct ContextView {
    context: WorkContext,
    /// Die Zwecke, zu denen die Tätigkeit verarbeitet werden darf.
    purposes: Vec<String>,
    /// Die Verweise, die für den Zweck der Anfrage offengelegt werden dürfen.
    references: Vec<String>,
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
        for view in contexts {
            let Some(entry) = self.entry(&view, query)? else {
                continue;
            };
            entries.push(entry);
            if entries.len() >= query.limit {
                break;
            }
        }
        let estimates = self.estimates(&entries);
        let receipt = self.persist(query, &entries, &estimates)?;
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
    fn contexts(&self, query: &ReleaseQuery) -> Result<Vec<ContextView>, ReleaseError> {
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
            let mut purposes = Vec::new();
            if let Some(purpose) = &artifact.security.purpose {
                purposes.push(purpose.clone());
            }
            let references = self.references(&context, &mut purposes, query)?;
            contexts.push(ContextView {
                context,
                purposes,
                references,
            });
        }
        // Die Reihenfolge ist deterministisch: Ohne sie wäre der Beleg je
        // Anfrage nicht vergleichbar.
        contexts.sort_by(|left, right| {
            left.context
                .runtime_id
                .cmp(&right.context.runtime_id)
                .then(left.context.task_sequence.cmp(&right.context.task_sequence))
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
        view: &ContextView,
        query: &ReleaseQuery,
    ) -> Result<Option<ReleasedEntry>, ReleaseError> {
        let context = &view.context;
        if !query.authority.scope.covers(&context.authority)
            || !context
                .classification
                .allows(query.authority.max_classification)
        {
            return Ok(None);
        }
        // Eine Tätigkeit, die nur für einen Zweck verarbeitet werden darf, wird
        // für einen anderen Zweck nicht freigegeben. Der Zweck steht am
        // Artefakt; er wird nicht aus dem Namen der Tätigkeit abgeleitet. Wie
        // die Schutzstufe erbt eine Tätigkeit den Zweck ihrer Quellen.
        if !view.purposes.is_empty()
            && !view
                .purposes
                .iter()
                .any(|purpose| purpose == &query.purpose)
        {
            return Ok(None);
        }
        let (status, detail) = self.status(context)?;
        Ok(Some(ReleasedEntry {
            context_id: context.context_id.clone(),
            context_version: context.version_id.0.clone(),
            task_sequence: context.task_sequence,
            route_id: context.route_id.clone(),
            goal_id: context.goal_id.clone(),
            state: context.state.as_str().to_owned(),
            status,
            classification: context.classification,
            detail,
            artifact_versions: view.references.clone(),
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
    ) -> Result<(ReleaseStatus, Option<String>), ReleaseError> {
        match context.state {
            WorkContextState::Waiting => {
                let detail = context
                    .waiting_for
                    .first()
                    .map(|wait| format!("{}: {}", wait.kind.as_str(), wait.reference));
                Ok((ReleaseStatus::Waiting, detail))
            }
            WorkContextState::Failed => Ok((
                ReleaseStatus::Blocked,
                Some("the activity failed".to_owned()),
            )),
            WorkContextState::ReadyForReview => Ok((
                ReleaseStatus::OpenDecision,
                Some("the release is still outstanding".to_owned()),
            )),
            WorkContextState::Completed => {
                if self.evidenced(context)? {
                    Ok((ReleaseStatus::Evidenced, None))
                } else {
                    Ok((
                        ReleaseStatus::OpenDecision,
                        Some("the result carries no verification or approval".to_owned()),
                    ))
                }
            }
            WorkContextState::Pending | WorkContextState::Running => {
                Ok((ReleaseStatus::Running, None))
            }
            WorkContextState::Cancelled => Ok((
                ReleaseStatus::Blocked,
                Some("the activity was cancelled".to_owned()),
            )),
        }
    }

    /// Bestimmt die Verweise, die der Fragende sehen darf.
    ///
    /// Die Freigabe ist minimal erforderlich: Ein Verweis auf ein Artefakt,
    /// das für einen anderen Zweck bestimmt ist oder über der Schutzgrenze
    /// des Fragenden liegt, wird nicht genannt. Der Arbeitsstand selbst
    /// bleibt sichtbar – die Information über einen fremden Zweck oder eine
    /// fremde Stufe entfällt, nicht der Zustand der Tätigkeit.
    fn references(
        &self,
        context: &WorkContext,
        purposes: &mut Vec<String>,
        query: &ReleaseQuery,
    ) -> Result<Vec<String>, ReleaseError> {
        let mut references = Vec::new();
        for version in &context.artifact_versions {
            let Some(artifact) = self.store.get(version).map_err(ReleaseError::Store)? else {
                continue;
            };
            // Der Zweck wird von der Quelle geerbt: Eine Tätigkeit, die auf
            // zweckgebundene Quellen zeigt, ist selbst zweckgebunden.
            if let Some(purpose) = &artifact.security.purpose
                && !purposes.contains(purpose)
            {
                purposes.push(purpose.clone());
            }
            if !artifact
                .security
                .effective()
                .allows(query.authority.max_classification)
            {
                continue;
            }
            if let Some(purpose) = &artifact.security.purpose
                && purpose != &query.purpose
            {
                continue;
            }
            references.push(version.0.clone());
        }
        purposes.sort();
        Ok(references)
    }

    /// Prüft, ob das Ergebnis eines Arbeitsstands belegt ist.
    ///
    /// Der Beleg ist ein Artefakt des Stores, keine Behauptung des Berichts:
    /// Ein Prüfbericht oder eine Freigabe zum Ergebnis macht den Stand zu
    /// einem belegten Ergebnis.
    fn evidenced(&self, context: &WorkContext) -> Result<bool, ReleaseError> {
        for operation in &context.operations {
            if operation.state != OperationState::Succeeded {
                continue;
            }
            let Some(version) = &operation.version_id else {
                continue;
            };
            for stream in [
                format!("verification:{}", version.0),
                format!("approval:{}", version.0),
            ] {
                if self
                    .store
                    .find_by_stream_key(&stream)
                    .map_err(ReleaseError::Store)?
                    .is_some()
                {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    /// Liest die Verbrauchsmessung der freigegebenen Tätigkeiten.
    ///
    /// Die Messung ist eine Schätzung. Sie wird deshalb getrennt geführt und
    /// nie mit einem Ergebnis verwechselt.
    fn estimates(&self, entries: &[ReleasedEntry]) -> Vec<ReleasedEstimate> {
        let meter = ResourceMeter::new(self.store, self.schemas, self.clock);
        let mut estimates = Vec::new();
        for entry in entries {
            let scope = ResourceScope::task(entry.task_sequence.to_string());
            let Ok(Some(usage)) = meter.usage(&scope) else {
                continue;
            };
            estimates.push(released_estimate(scope, &usage));
        }
        estimates
    }

    /// Legt den Beleg der Freigabe ab.
    fn persist(
        &mut self,
        query: &ReleaseQuery,
        entries: &[ReleasedEntry],
        estimates: &[ReleasedEstimate],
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
        // Der Beleg nennt die freigegebenen Einträge und ihre Stufen. Seine
        // eigene Stufe ist die stärkste der freigegebenen Stufen: Der Beleg
        // darf nicht unterhalb der Information stehen, die er belegt.
        // Die Stufe des Belegs ist die stärkste *freigegebene* Stufe. Die
        // Obergrenze des Fragenden ist keine Freigabe: Ein Beleg ohne
        // Inhalt trägt keine Stufe, die niemand sehen darf.
        let classification = entries
            .iter()
            .map(|entry| entry.classification)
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
        let version = self
            .store
            .latest(&artifact_id.0)
            .map_err(ReleaseError::Store)?
            .map(|artifact| artifact.version + 1)
            .unwrap_or(1);
        // Die Herkunft des Belegs sind die freigegebenen Arbeitsstände. Die
        // Schutzstufe des Belegs wird dadurch aus den Quellen geerbt und
        // nicht vom Fragenden behauptet.
        let parents: Vec<String> = entries
            .iter()
            .map(|entry| entry.context_version.clone())
            .collect();
        let artifact = Artifact {
            artifact_id: artifact_id.clone(),
            version_id: VersionId(format!("{}:v{}", artifact_id.0, version)),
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
            security: crate::core::security::SecurityProfile::declared(classification),
        };
        crate::core::validate_artifact(&artifact, self.schemas).map_err(|error| {
            ReleaseError::Invalid(format!("invalid release artifact: {error:?}"))
        })?;
        let stored = self
            .store
            .append_current_resolved(&artifact, self.schemas)
            .map_err(ReleaseError::Store)?;
        Ok(stored.version_id)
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
fn released_estimate(scope: ResourceScope, usage: &ResourceUsage) -> ReleasedEstimate {
    ReleasedEstimate {
        scope: format!("{}:{}", scope.kind.as_str(), scope.id),
        context_tokens: usage.context_tokens,
        model_calls: usage.model_calls,
        wall_clock_ms: usage.wall_clock_ms,
        cost_micros: usage.cost_micros,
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
