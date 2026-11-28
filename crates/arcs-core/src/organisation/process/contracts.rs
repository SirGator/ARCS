//! Verträge der betrieblichen Prozesskette.
//!
//! Ein Prozess beschreibt die Stufen, die einen Fall zurückschreiben, und die
//! Bedingungen, unter denen eine Stufe als abgeschlossen gilt. Die Kette ist
//! fachneutral: Sie kennt keine Abteilung, kein Produkt und keinen festen
//! Ablauf. Erst die Vorlage (`ProcessTemplate`) trägt die fachlichen Inhalte.
//!
//! Jede Bedingung ist überprüfbar und arbeitet auf Artefakten, die bereits im
//! Store liegen. Der Core erfindet keine Nachweise und keine Fortschritte.

use serde::{Deserialize, Serialize};

use crate::adapters::CapabilityRef;
use crate::core::{Actor, Classification, SchemaId, VersionId};
use crate::decision::autonomy::Environment;

/// Schema-Vertrag einer Prozessvorlage.
pub const TEMPLATE_SCHEMA: &str = "arcs.process_template.v1";
/// Schema-Vertrag einer Prozessausführung.
pub const RUN_SCHEMA: &str = "arcs.process_run.v1";

/// Erzeuger der Prozessartefakte im Core.
pub const PUBLISHER: &str = "arcs.organisation.process";

/// Obergrenze für Stufen je Vorlage.
pub const MAX_STEPS: usize = 64;
/// Obergrenze für Nachweise je Stufe.
pub const MAX_REQUIRED_EVIDENCE: usize = 32;
/// Obergrenze für Belege je abgeschlossener Stufe.
pub const MAX_STEP_EVIDENCE: usize = 64;

/// Bedingung, unter denen eine Stufe als abgeschlossen gilt.
///
/// Die Bedingungen sind überprüfbar und greifen auf vorhandene Artefakte zu.
/// Der Core behauptet keine Freigabe, die sich nicht aus den Belegen ergibt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "gate", rename_all = "snake_case")]
pub enum StepGate {
    /// Keine zusätzliche Bedingung.
    Open,
    /// Die Belege müssen von einer anderen Instanz stammen als die der
    /// vorangehenden Stufe. Damit gilt ein bestandener Vorschlag allein
    /// nicht als Prüfung.
    IndependentVerification,
    /// Unter den Belegen muss eine Entscheidung eines Menschen liegen.
    HumanDecision,
    /// Unter den Belegen muss ein Artefakt des genannten Vertrags liegen.
    ///
    /// Damit lässt sich etwa ein formaler Nachweis verlangen, ohne den
    /// Prozess an einen bestimmten Formalismus zu binden.
    Evidence { schema_id: SchemaId },
}

/// Eine Stufe einer Prozesskette.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProcessStep {
    /// Stabile Kennung der Stufe innerhalb der Vorlage.
    pub step_id: String,
    /// Kurzer Titel der Stufe.
    pub title: String,
    /// Rolle, die die Stufe verantwortet (Kennung eines Elements).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role_id: Option<String>,
    /// Umgebung, in der die Stufe wirkt.
    pub environment: Environment,
    /// Fähigkeit, die die Stufe ausführt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capability: Option<CapabilityRef>,
    /// Verträge, die als Beleg der Stufe vorliegen müssen.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub required_evidence: Vec<SchemaId>,
    /// Bedingung für den Abschluss der Stufe.
    pub gate: StepGate,
    /// Kosten der Stufe in Mikroeinheiten.
    pub cost_micros: u64,
}

/// Entwurf einer Prozessvorlage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessTemplateDraft {
    pub template_id: String,
    pub title: String,
    pub steps: Vec<ProcessStep>,
}

impl ProcessTemplateDraft {
    /// Erzeugt einen Entwurf mit den Grundaussagen.
    pub fn new(template_id: impl Into<String>, title: impl Into<String>) -> Self {
        Self {
            template_id: template_id.into(),
            title: title.into(),
            steps: Vec::new(),
        }
    }

    /// Setzt die Stufen der Kette.
    pub fn with_steps(mut self, steps: impl IntoIterator<Item = ProcessStep>) -> Self {
        self.steps = steps.into_iter().collect();
        self
    }
}

/// Die persistierte Prozessvorlage.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProcessTemplate {
    /// Stabile Kennung der Vorlage.
    pub template_id: String,
    /// Kurzer Titel der Vorlage.
    pub title: String,
    /// Stufen der Kette in Ausführungsreihenfolge.
    pub steps: Vec<ProcessStep>,
    /// Version und Version-ID des gespeicherten Artefakts.
    pub version: u64,
    /// Version-ID des gespeicherten Artefakts.
    pub version_id: VersionId,
    /// Wirksame Schutzstufe der Vorlage.
    pub classification: Classification,
}

/// Zustand einer Prozessausführung.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProcessState {
    /// Die Kette läuft; die aktuelle Stufe ist offen.
    Running,
    /// Die Kette ist vollständig durchlaufen.
    Completed,
    /// Die Kette wurde abgebrochen.
    Failed,
}

impl ProcessState {
    /// Stabile Kurzbezeichnung für Protokolle und Berichte.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Failed => "failed",
        }
    }
}

/// Eine abgeschlossene Stufe.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CompletedStep {
    /// Kennung der Stufe.
    pub step_id: String,
    /// Belege der Stufe.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub evidence: Vec<VersionId>,
    /// Instanz, die die Stufe ausgeführt hat.
    pub performed_by: Actor,
    /// Kosten der Stufe in Mikroeinheiten.
    pub cost_micros: u64,
}

/// Die persistierte Prozessausführung.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProcessRun {
    /// Stabile Kennung der Ausführung.
    pub run_id: String,
    /// Vorlage, nach der die Kette läuft.
    pub template_id: String,
    /// Version der Vorlage, nach der die Kette läuft.
    pub template_version: u64,
    /// Version-ID der Vorlage, nach der die Kette läuft.
    ///
    /// Die Ausführung bleibt an diese Version gebunden. Eine spätere
    /// Änderung der Vorlage verändert einen laufenden Prozess nicht.
    pub template_version_id: VersionId,
    /// Fall, den die Kette bearbeitet.
    pub case_id: String,
    /// Zustand der Ausführung.
    pub state: ProcessState,
    /// Index der aktuellen Stufe.
    pub current_step: usize,
    /// Abgeschlossene Stufen in Ausführungsreihenfolge.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub completed: Vec<CompletedStep>,
    /// Verbrauchtes Budget des Laufs in Mikroeinheiten.
    pub spent_micros: u64,
    /// Budget, das den Lauf begrenzt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget_id: Option<String>,
    /// Version und Version-ID des gespeicherten Artefakts.
    pub version: u64,
    /// Version-ID des gespeicherten Artefakts.
    pub version_id: VersionId,
    /// Wirksame Schutzstufe des Laufs.
    pub classification: Classification,
}

/// Fehler der Prozesskette.
#[derive(Debug)]
pub enum ProcessError {
    /// Der Store hat die Änderung nicht angenommen.
    Store(crate::store::StoreError),
    /// Die Anfrage ist strukturell unzulässig.
    Invalid(String),
    /// Die Vorlage existiert nicht.
    UnknownTemplate(String),
    /// Der Fall existiert nicht.
    UnknownCase(String),
    /// Die Ausführung existiert nicht.
    UnknownRun(String),
    /// Ein Beleg verweist auf ein nicht vorhandenes Artefakt.
    UnknownArtifact(VersionId),
    /// Der Fall ist noch nicht planungsreif.
    CaseNotReady(String),
    /// Die Stufe ist nicht die aktuelle Stufe.
    WrongStep {
        /// Erwartete Stufe.
        expected: String,
        /// Genannte Stufe.
        given: String,
    },
    /// Ein Nachweis der Stufe fehlt.
    MissingEvidence {
        /// Kennung der Stufe.
        step_id: String,
        /// Vertrag des fehlenden Nachweises.
        schema_id: String,
    },
    /// Die Bedingung der Stufe ist nicht erfüllt.
    GateNotSatisfied {
        /// Kennung der Stufe.
        step_id: String,
        /// Grund der Ablehnung.
        reason: String,
    },
    /// Das Budget des Laufs würde überschritten.
    BudgetExceeded {
        /// Kennung des Budgets.
        budget_id: String,
        /// Obergrenze.
        limit: u64,
        /// Verbrauch nach der Stufe.
        used: u64,
    },
    /// Für den Lauf ist kein Budget hinterlegt.
    NoBudgetConfigured,
}

impl From<crate::store::StoreError> for ProcessError {
    fn from(value: crate::store::StoreError) -> Self {
        ProcessError::Store(value)
    }
}

/// Erzeugt einen Fehler für eine unzulässige Anfrage.
pub(crate) fn invalid(message: impl Into<String>) -> ProcessError {
    ProcessError::Invalid(message.into())
}
