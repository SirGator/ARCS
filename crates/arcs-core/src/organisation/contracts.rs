//! Verträge des Organisations- und Fallmodells.
//!
//! Das Modell trennt drei Dinge, die im Betrieb leicht vermischt werden:
//!
//! - **Organisationale Elemente** beschreiben, wer was verantwortet, welche
//!   Ziele, Regeln, Budgets, Fristen und Risiken gelten. Sie sind Daten, keine
//!   Programmlogik: Der Core kennt keine Organisation.
//! - **Fälle** bündeln eine zu bearbeitende Angelegenheit mit ihrem
//!   epistemischen Register: bestätigte Anforderungen, Annahmen, abgeleitete
//!   Hypothesen und offene Fragen.
//! - **Prozesse** beschreiben die Schritte, die einen Fall zurückschreiben.
//!
//! Die heterarchische Ordnung bleibt ausdrücklich erhalten: Ein Element kann
//! eine übergeordnete Instanz (`parent`) und gleichrangige Partner (`peers`)
//! benennen, ohne dass daraus eine feste Befehlsfolge entsteht.

use serde::{Deserialize, Serialize};

use crate::core::{Classification, VersionId};

/// Schema-Vertrag eines organisationalen Elements.
pub const ELEMENT_SCHEMA: &str = "arcs.organisation_element.v1";
/// Schema-Vertrag eines Falles mit epistemischem Register.
pub const CASE_SCHEMA: &str = "arcs.business_case.v1";

/// Erzeuger der Organisations- und Fallartefakte im Core.
pub const PUBLISHER: &str = "arcs.organisation";

/// Obergrenze für Freitextfelder.
pub const MAX_TEXT_BYTES: usize = 512;
/// Obergrenze für die Kennung eines Elements oder Falls.
pub const MAX_ID_BYTES: usize = 128;
/// Obergrenze für Merkmalslisten eines Elements.
pub const MAX_LIST_ITEMS: usize = 64;
/// Obergrenze für Aussagen in einem Fall.
pub const MAX_STATEMENTS: usize = 256;
/// Obergrenze für Belege je Aussage.
pub const MAX_EVIDENCE: usize = 32;
/// Obergrenze für die Kette übergeordneter Elemente.
pub const MAX_ANCESTRY: usize = 32;

/// Art eines organisationalen Elements.
///
/// Die Arten entsprechen den in BIZ-01 genannten Bestandteilen einer
/// Organisation. Der Core kennt keine konkrete Organisation und keine
/// fachlichen Sonderregeln zu einzelnen Arten; er prüft nur, dass die zu einer
/// Art nötigen Angaben vorhanden sind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ElementKind {
    /// Ein Ziel, das verfolgt wird.
    Objective,
    /// Eine Rolle mit Zuständigkeiten.
    Role,
    /// Ein Budget mit Grenze und Währung.
    Budget,
    /// Eine Regel, die das Handeln bindet.
    Rule,
    /// Eine beteiligte Partei.
    Stakeholder,
    /// Ein Risiko mit Auswirkung.
    Risk,
    /// Eine Frist.
    Deadline,
    /// Eine Entscheidungsverantwortung.
    DecisionAuthority,
}

impl ElementKind {
    /// Stabile Kurzbezeichnung für Protokolle und Berichte.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Objective => "objective",
            Self::Role => "role",
            Self::Budget => "budget",
            Self::Rule => "rule",
            Self::Stakeholder => "stakeholder",
            Self::Risk => "risk",
            Self::Deadline => "deadline",
            Self::DecisionAuthority => "decision_authority",
        }
    }
}

/// Zustand eines organisationalen Elements.
///
/// `Retired` ersetzt kein Löschen: Das Element bleibt mit seiner Historie
/// sichtbar und belegt die frühere Arbeit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ElementStatus {
    /// Das Element ist gültig.
    Active,
    /// Das Element ist zurückgezogen.
    Retired,
}

impl ElementStatus {
    /// Stabile Kurzbezeichnung für Protokolle und Berichte.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Retired => "retired",
        }
    }
}

/// Ein Budget, das einem Element zugeordnet ist.
///
/// Die Grenze wird hier nur beschrieben. Die Durchsetzung bleibt bei den
/// vorhandenen Mechanismen: dem Budget der kontrollierten Autonomie und dem
/// Grant des Adapters. Das Budget bindet sich über seine `budget_id` an das
/// bestehende Budgetkonzept und erfindet kein zweites.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OrganisationalBudget {
    /// Kennung des Budgets im bestehenden Budgetkonzept.
    pub budget_id: String,
    /// Währung der Grenze.
    pub currency: String,
    /// Obergrenze in der Währung.
    pub limit: u64,
}

/// Ein organisationales Element.
///
/// Das Element bündelt die Angaben, die eine Organisation für ihre Arbeit
/// braucht: Zuständigkeiten, Ziele, Regeln, Fähigkeiten, Budget, Frist,
/// Entscheidungsverantwortung und Risiken. Welche Felder belegt sind, hängt
/// von der Art ab.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OrganisationElement {
    /// Stabile Kennung des Elements.
    pub element_id: String,
    /// Art des Elements.
    pub kind: ElementKind,
    /// Kurzer Titel des Elements.
    pub title: String,
    /// Zustand des Elements.
    pub status: ElementStatus,
    /// Übergeordnetes Element, wenn es eines gibt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    /// Gleichrangige Partner, mit denen zusammengearbeitet wird.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub peers: Vec<String>,
    /// Zuständigkeiten des Elements.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub responsibilities: Vec<String>,
    /// Ziele des Elements.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub goals: Vec<String>,
    /// Regeln, die das Element binden.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub policies: Vec<String>,
    /// Fähigkeiten, die das Element verwenden darf.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub capabilities: Vec<String>,
    /// Budget des Elements.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget: Option<OrganisationalBudget>,
    /// Frist des Elements.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deadline: Option<String>,
    /// Element, das für dieses Element entscheidet.
    ///
    /// Ohne diese Angabe entscheidet die nächste übergeordnete Instanz.
    /// Ein Element der Art `DecisionAuthority` trägt die Entscheidungsverant-
    /// wortung selbst und braucht daher keine weitere Angabe.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision_authority: Option<String>,
    /// Risiken, die dem Element zugerechnet werden.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub risks: Vec<String>,
    /// Version und Version-ID des gespeicherten Artefakts.
    pub version: u64,
    /// Version-ID des gespeicherten Artefakts.
    pub version_id: VersionId,
    /// Wirksame Schutzstufe des Elements.
    pub classification: Classification,
}

/// Entwurf eines neuen organisationalen Elements.
///
/// Der Entwurf trägt noch keine Version. Der Core vergibt sie beim Schreiben.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ElementDraft {
    pub element_id: String,
    pub kind: ElementKind,
    pub title: String,
    pub status: ElementStatus,
    pub parent: Option<String>,
    pub peers: Vec<String>,
    pub responsibilities: Vec<String>,
    pub goals: Vec<String>,
    pub policies: Vec<String>,
    pub capabilities: Vec<String>,
    pub budget: Option<OrganisationalBudget>,
    pub deadline: Option<String>,
    pub decision_authority: Option<String>,
    pub risks: Vec<String>,
}

impl ElementDraft {
    /// Erzeugt einen Entwurf mit den Grundaussagen.
    pub fn new(element_id: impl Into<String>, kind: ElementKind, title: impl Into<String>) -> Self {
        Self {
            element_id: element_id.into(),
            kind,
            title: title.into(),
            status: ElementStatus::Active,
            parent: None,
            peers: Vec::new(),
            responsibilities: Vec::new(),
            goals: Vec::new(),
            policies: Vec::new(),
            capabilities: Vec::new(),
            budget: None,
            deadline: None,
            decision_authority: None,
            risks: Vec::new(),
        }
    }

    /// Setzt die übergeordnete Instanz.
    pub fn with_parent(mut self, parent: impl Into<String>) -> Self {
        self.parent = Some(parent.into());
        self
    }

    /// Setzt gleichrangige Partner.
    pub fn with_peers(mut self, peers: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.peers = peers.into_iter().map(Into::into).collect();
        self
    }

    /// Setzt die Zuständigkeiten.
    pub fn with_responsibilities(
        mut self,
        responsibilities: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self {
        self.responsibilities = responsibilities.into_iter().map(Into::into).collect();
        self
    }

    /// Setzt die Ziele.
    pub fn with_goals(mut self, goals: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.goals = goals.into_iter().map(Into::into).collect();
        self
    }

    /// Setzt die bindenden Regeln.
    pub fn with_policies(mut self, policies: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.policies = policies.into_iter().map(Into::into).collect();
        self
    }

    /// Setzt das Budget.
    pub fn with_budget(mut self, budget: OrganisationalBudget) -> Self {
        self.budget = Some(budget);
        self
    }

    /// Setzt die Frist.
    pub fn with_deadline(mut self, deadline: impl Into<String>) -> Self {
        self.deadline = Some(deadline.into());
        self
    }

    /// Setzt die entscheidungsverantwortliche Instanz.
    pub fn with_decision_authority(mut self, authority: impl Into<String>) -> Self {
        self.decision_authority = Some(authority.into());
        self
    }

    /// Setzt die zugerechneten Risiken.
    pub fn with_risks(mut self, risks: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.risks = risks.into_iter().map(Into::into).collect();
        self
    }
}

/// Epistemische Art einer Aussage innerhalb eines Falls.
///
/// Die Arten trennen das, was BIZ-02 verlangt: bestätigte Anforderungen,
/// Annahmen, abgeleitete Hypothesen und offene Fragen. Die Trennung ist
/// belegbar, weil jede Art eigene Nachweise verlangt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StatementKind {
    /// Eine bestätigte Anforderung. Sie trägt mindestens einen Beleg.
    Requirement,
    /// Eine unbelegte Annahme. Sie wird behauptet, nicht belegt.
    Assumption,
    /// Eine aus anderen Aussagen abgeleitete Hypothese. Sie trägt Herleitungen.
    Hypothesis,
    /// Eine offene Frage. Sie wartet auf eine belegte Antwort.
    OpenQuestion,
}

impl StatementKind {
    /// Stabile Kurzbezeichnung für Protokolle und Berichte.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Requirement => "requirement",
            Self::Assumption => "assumption",
            Self::Hypothesis => "hypothesis",
            Self::OpenQuestion => "open_question",
        }
    }
}

/// Zustand einer Aussage innerhalb eines Falls.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StatementStatus {
    /// Die Aussage ist im Register geführt.
    Open,
    /// Die Aussage wurde zurückgezogen.
    Retracted,
}

impl StatementStatus {
    /// Stabile Kurzbezeichnung für Protokolle und Berichte.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Retracted => "retracted",
        }
    }
}

/// Eine Aussage im epistemischen Register eines Falls.
///
/// Jede Aussage nennt ihre Art und die Nachweise, die diese Art verlangt. Ein
/// Register, in dem eine bestätigte Anforderung keinen Beleg trägt, ist kein
/// belastbarer Beleg der Bestätigung.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CaseStatement {
    /// Stabile Kennung der Aussage innerhalb des Falls.
    pub statement_id: String,
    /// Epistemische Art der Aussage.
    pub kind: StatementKind,
    /// Inhalt der Aussage.
    pub text: String,
    /// Belegte Artefaktversionen. Nur bestätigte Anforderungen tragen Belege.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub evidence: Vec<VersionId>,
    /// Aussagen, aus denen diese Aussage abgeleitet wurde.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub derived_from: Vec<String>,
    /// Aussagen, die diese Aussage beantwortet.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub answers: Vec<String>,
    /// Risiken, die diese Aussage abdeckt.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub covers: Vec<String>,
    /// Zustand der Aussage.
    pub status: StatementStatus,
}

impl CaseStatement {
    /// Erzeugt eine Aussage der gegebenen Art.
    pub fn new(
        statement_id: impl Into<String>,
        kind: StatementKind,
        text: impl Into<String>,
    ) -> Self {
        Self {
            statement_id: statement_id.into(),
            kind,
            text: text.into(),
            evidence: Vec::new(),
            derived_from: Vec::new(),
            answers: Vec::new(),
            covers: Vec::new(),
            status: StatementStatus::Open,
        }
    }

    /// Setzt die Belege einer bestätigten Anforderung.
    pub fn with_evidence(mut self, evidence: impl IntoIterator<Item = VersionId>) -> Self {
        self.evidence = evidence.into_iter().collect();
        self
    }

    /// Setzt die Herleitungen einer Hypothese.
    pub fn with_derived_from(
        mut self,
        derived_from: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self {
        self.derived_from = derived_from.into_iter().map(Into::into).collect();
        self
    }

    /// Setzt die Aussagen, die diese Aussage beantwortet.
    pub fn with_answers(mut self, answers: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.answers = answers.into_iter().map(Into::into).collect();
        self
    }

    /// Setzt die Risiken, die diese Aussage abdeckt.
    pub fn with_covers(mut self, covers: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.covers = covers.into_iter().map(Into::into).collect();
        self
    }
}

/// Zustand eines Falls.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CaseState {
    /// Der Fall ist aufgenommen, das Register ist noch unvollständig.
    Intake,
    /// Das Register wird ergänzt; offene Fragen blockieren die Planung.
    Clarifying,
    /// Das Register ist belastbar, die Planung darf beginnen.
    Ready,
    /// Der Fall wird bearbeitet.
    InProgress,
    /// Der Fall ist abgeschlossen.
    Closed,
}

impl CaseState {
    /// Stabile Kurzbezeichnung für Protokolle und Berichte.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Intake => "intake",
            Self::Clarifying => "clarifying",
            Self::Ready => "ready",
            Self::InProgress => "in_progress",
            Self::Closed => "closed",
        }
    }
}

/// Ein zu bearbeitender Fall mit seinem epistemischen Register.
///
/// Der Fall ist das fachneutrale Gegenstück zu einem „Kundenauftrag", einem
/// „Fehlerbericht" oder einem sonstigen Ereignis. Er bindet die Organisation
/// (Ziel, Rollen, Budget, Risiken) an das epistemische Register und damit an
/// die Frage, was belegt ist und was noch geklärt werden muss.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BusinessCase {
    /// Stabile Kennung des Falls.
    pub case_id: String,
    /// Kurzer Titel des Falls.
    pub title: String,
    /// Zustand des Falls.
    pub state: CaseState,
    /// Element, das das Ziel des Falls beschreibt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub objective: Option<String>,
    /// Rollen, die den Fall bearbeiten.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub roles: Vec<String>,
    /// Budget des Falls.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget: Option<OrganisationalBudget>,
    /// Risiken, die den Fall betreffen.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub risks: Vec<String>,
    /// Epistemisches Register des Falls.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub statements: Vec<CaseStatement>,
    /// Version und Version-ID des gespeicherten Artefakts.
    pub version: u64,
    /// Version-ID des gespeicherten Artefakts.
    pub version_id: VersionId,
    /// Wirksame Schutzstufe des Falls.
    pub classification: Classification,
}

/// Entwurf eines neuen Falls.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaseDraft {
    pub case_id: String,
    pub title: String,
    pub objective: Option<String>,
    pub roles: Vec<String>,
    pub budget: Option<OrganisationalBudget>,
    pub risks: Vec<String>,
    pub statements: Vec<CaseStatement>,
}

impl CaseDraft {
    /// Erzeugt einen Entwurf mit den Grundaussagen.
    pub fn new(case_id: impl Into<String>, title: impl Into<String>) -> Self {
        Self {
            case_id: case_id.into(),
            title: title.into(),
            objective: None,
            roles: Vec::new(),
            budget: None,
            risks: Vec::new(),
            statements: Vec::new(),
        }
    }

    /// Setzt das Ziel des Falls.
    pub fn with_objective(mut self, objective: impl Into<String>) -> Self {
        self.objective = Some(objective.into());
        self
    }

    /// Setzt die bearbeitenden Rollen.
    pub fn with_roles(mut self, roles: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.roles = roles.into_iter().map(Into::into).collect();
        self
    }

    /// Setzt das Budget des Falls.
    pub fn with_budget(mut self, budget: OrganisationalBudget) -> Self {
        self.budget = Some(budget);
        self
    }

    /// Setzt die betroffenen Risiken.
    pub fn with_risks(mut self, risks: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.risks = risks.into_iter().map(Into::into).collect();
        self
    }
}

/// Grund, der die Planung eines Falls blockiert.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum BlockingReason {
    /// Eine offene Frage ist noch nicht beantwortet.
    OpenQuestion {
        /// Kennung der offenen Frage.
        statement_id: String,
    },
    /// Eine bestätigte Anforderung trägt keinen Beleg.
    MissingEvidence {
        /// Kennung der Aussage.
        statement_id: String,
    },
    /// Eine Aussage verweist auf eine Aussage, die es nicht gibt.
    DanglingReference {
        /// Kennung der Aussage.
        statement_id: String,
        /// Kennung der fehlenden Aussage.
        referenced_id: String,
    },
}

/// Ergebnis der Prüfung eines Falls.
///
/// Die Prüfung trennt das, was belegt ist, von dem, was geschätzt oder offen
/// ist. Sie behauptet keine Fortschritte, die nicht aus dem Register
/// hervorgehen.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CaseAssessment {
    /// Kennung des geprüften Falls.
    pub case_id: String,
    /// Bestätigte Anforderungen.
    pub confirmed: Vec<String>,
    /// Unbelegte Annahmen.
    pub assumptions: Vec<String>,
    /// Abgeleitete Hypothesen.
    pub hypotheses: Vec<String>,
    /// Offene, unbeantwortete Fragen.
    pub open_questions: Vec<String>,
    /// Beantwortete Fragen.
    pub answered_questions: Vec<String>,
    /// Aussagen, deren Beleg fehlt.
    pub missing_evidence: Vec<String>,
    /// Fehlende Anforderungen: unbeantwortete Fragen ohne belegte Antwort.
    pub missing_requirements: Vec<String>,
    /// Risiken des Falls, die keine bestätigte Anforderung abdeckt.
    pub uncovered_risks: Vec<String>,
    /// Gründe, die die Planung blockieren.
    pub blocking: Vec<BlockingReason>,
    /// Ob der Fall planungsreif ist.
    pub ready_for_planning: bool,
    /// Der ermittelte Zustand des Falls.
    pub state: CaseState,
}

/// Fehler des Organisations- und Fallmodells.
#[derive(Debug)]
pub enum OrganisationError {
    /// Der Store hat die Änderung nicht angenommen.
    Store(crate::store::StoreError),
    /// Die Anfrage ist strukturell unzulässig.
    Invalid(String),
    /// Ein referenziertes Element existiert nicht.
    UnknownElement(String),
    /// Ein referenziertes Artefakt existiert nicht.
    UnknownArtifact(VersionId),
    /// Der Fall existiert nicht.
    UnknownCase(String),
    /// Der Fall wurde verändert, während er bearbeitet wurde.
    Conflict(String),
}

impl From<crate::store::StoreError> for OrganisationError {
    fn from(value: crate::store::StoreError) -> Self {
        OrganisationError::Store(value)
    }
}

/// Erzeugt einen Fehler für eine unzulässige Anfrage.
pub(crate) fn invalid(message: impl Into<String>) -> OrganisationError {
    OrganisationError::Invalid(message.into())
}
