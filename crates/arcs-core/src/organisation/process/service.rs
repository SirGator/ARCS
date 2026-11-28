//! Dienst für die betriebliche Prozesskette.
//!
//! Der Dienst führt keine fachlichen Abläufe aus. Er prüft, ob eine Stufe die
//! Bedingungen ihrer Vorlage erfüllt, und schreibt den Fortschritt als
//! versioniertes Core-Artefakt fort. Alle Bedingungen greifen auf Artefakte
//! zu, die bereits im Store liegen: Belege, Erzeuger der Belege und das
//! bestehende Budgetkonzept der kontrollierten Autonomie.

use std::collections::BTreeSet;

use super::*;
use crate::core::security::Classification;
use crate::core::{Actor, ActorType, Clock, SchemaId, SchemaRegistry, VersionId};
use crate::decision::autonomy::BUDGET_SCHEMA;
use crate::store::SqliteArtifactStore;

use super::super::service::assess_case;

/// Dienst für Prozessvorlagen und Prozessausführungen.
pub struct ProcessService<'a> {
    store: &'a SqliteArtifactStore,
    schemas: &'a SchemaRegistry,
    clock: &'a dyn Clock,
}

impl<'a> ProcessService<'a> {
    /// Erzeugt den Dienst.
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

    /// Schreibt eine Prozessvorlage.
    ///
    /// Eine bekannte Vorlage wird als neue Version fortgeschrieben. Ein Lauf
    /// bleibt an die Version gebunden, mit der er begonnen hat; eine spätere
    /// Änderung der Vorlage verändert einen laufenden Prozess nicht.
    pub fn publish_template(
        &self,
        draft: &ProcessTemplateDraft,
    ) -> Result<ProcessTemplate, ProcessError> {
        validate_template(draft)?;
        let existing = self.current_template(&draft.template_id)?;
        let payload = records::TemplatePayload {
            template_id: draft.template_id.clone(),
            title: draft.title.clone(),
            steps: draft.steps.clone(),
        };
        let version = existing.as_ref().map_or(1, |template| template.version + 1);
        let artifact = records::make_template(
            &payload,
            version,
            existing.as_ref().map(|template| &template.version_id),
            Classification::DEFAULT,
            self.clock,
            self.schemas,
        )?;
        let stored = self
            .store
            .append_current_resolved(&artifact, self.schemas)?;
        records::parse_template(&stored)
    }

    /// Liest die aktuelle Prozessvorlage.
    pub fn current_template(
        &self,
        template_id: &str,
    ) -> Result<Option<ProcessTemplate>, ProcessError> {
        let Some(artifact) = self.store.current(
            &records::template_subject(template_id),
            &SchemaId(TEMPLATE_SCHEMA.into()),
        )?
        else {
            return Ok(None);
        };
        Ok(Some(records::parse_template(&artifact)?))
    }

    /// Startet eine Prozessausführung für einen Fall.
    ///
    /// Der Fall muss planungsreif sein. Solange eine offene Frage oder eine
    /// unbelegte Anforderung im Register steht, wird der Lauf abgelehnt: Ein
    /// Prozess darf nicht an einem ungeklärten Fall beginnen.
    pub fn open_run(
        &self,
        template_id: &str,
        run_id: &str,
        case_id: &str,
        budget_id: Option<String>,
    ) -> Result<ProcessRun, ProcessError> {
        if let Some(existing) = self.current_run(run_id)? {
            return Ok(existing);
        }
        let template = self
            .current_template(template_id)?
            .ok_or_else(|| ProcessError::UnknownTemplate(template_id.to_owned()))?;
        let case = self.read_case(case_id)?;
        let assessment = assess_case(&case);
        if !assessment.ready_for_planning {
            return Err(ProcessError::CaseNotReady(case_id.to_owned()));
        }
        let payload = records::RunPayload {
            run_id: run_id.to_owned(),
            template_id: template.template_id.clone(),
            template_version: template.version,
            template_version_id: template.version_id.clone(),
            case_id: case_id.to_owned(),
            state: ProcessState::Running,
            current_step: 0,
            completed: Vec::new(),
            spent_micros: 0,
            budget_id,
        };
        let artifact = records::make_run(
            &payload,
            1,
            None,
            case.classification,
            self.clock,
            self.schemas,
        )?;
        let stored = self
            .store
            .append_current_resolved(&artifact, self.schemas)?;
        records::parse_run(&stored)
    }

    /// Liest die aktuelle Prozessausführung.
    pub fn current_run(&self, run_id: &str) -> Result<Option<ProcessRun>, ProcessError> {
        let Some(artifact) = self
            .store
            .current(&records::run_subject(run_id), &SchemaId(RUN_SCHEMA.into()))?
        else {
            return Ok(None);
        };
        Ok(Some(records::parse_run(&artifact)?))
    }

    /// Leitet die Laufkennung aus Fall und Vorlage ab.
    ///
    /// Die Ableitung bleibt im Core. Ein Host oder Werkzeug muss die Regel
    /// nicht kennen, um denselben Lauf wiederzufinden: Fall und Vorlage
    /// bestimmen ihn eindeutig.
    pub fn run_id_for_case(template_id: &str, case_id: &str) -> String {
        format!("run-{case_id}-{template_id}")
    }

    /// Startet den Lauf eines Falls, ohne die Laufkennung zu kennen.
    ///
    /// Der Aufruf ist idempotent: Ein vorhandener Lauf wird unverändert
    /// zurückgegeben. Damit entsteht durch einen Neustart kein zweiter Lauf
    /// und kein zweiter Fortschrittsnachweis.
    pub fn open_run_for_case(
        &self,
        template_id: &str,
        case_id: &str,
        budget_id: Option<String>,
    ) -> Result<ProcessRun, ProcessError> {
        let run_id = Self::run_id_for_case(template_id, case_id);
        self.open_run(template_id, &run_id, case_id, budget_id)
    }

    /// Liest die vollständige Historie einer Prozessausführung.
    pub fn history(&self, run_id: &str) -> Result<Vec<ProcessRun>, ProcessError> {
        let artifacts = self
            .store
            .history(&records::run_subject(run_id), &SchemaId(RUN_SCHEMA.into()))?;
        artifacts.iter().map(records::parse_run).collect()
    }

    /// Schreibt den Abschluss einer Stufe fort.
    ///
    /// Der Aufruf prüft die Reihenfolge, die verlangten Nachweise, die
    /// Bedingung der Stufe und das Budget des Laufs. Erst danach rückt der
    /// Lauf vor. Ein bestandener Vorschlag genügt für eine Stufe mit
    /// unabhängiger Prüfung nicht: Die Belege müssen von einer anderen
    /// Instanz stammen.
    pub fn complete_step(
        &self,
        run: &ProcessRun,
        step_id: &str,
        evidence: Vec<VersionId>,
        performed_by: Actor,
    ) -> Result<ProcessRun, ProcessError> {
        if run.state != ProcessState::Running {
            return Err(invalid("process run is not running"));
        }
        let template = self.read_template_version(&run.template_version_id)?;
        let step = template
            .steps
            .get(run.current_step)
            .ok_or_else(|| invalid("process run points past the last step"))?;
        if step.step_id != step_id {
            return Err(ProcessError::WrongStep {
                expected: step.step_id.clone(),
                given: step_id.to_owned(),
            });
        }
        if evidence.len() > MAX_STEP_EVIDENCE {
            return Err(invalid("too many evidence references"));
        }
        let artifacts = self.evidence_artifacts(&evidence)?;
        self.check_required_evidence(step, &artifacts)?;
        self.check_gate(run, step, &artifacts)?;
        self.check_budget(run, step)?;

        let mut completed = run.completed.clone();
        completed.push(CompletedStep {
            step_id: step.step_id.clone(),
            evidence,
            performed_by,
            cost_micros: step.cost_micros,
        });
        let next_step = run.current_step + 1;
        let state = if next_step >= template.steps.len() {
            ProcessState::Completed
        } else {
            ProcessState::Running
        };
        let payload = records::RunPayload {
            run_id: run.run_id.clone(),
            template_id: run.template_id.clone(),
            template_version: run.template_version,
            template_version_id: run.template_version_id.clone(),
            case_id: run.case_id.clone(),
            state,
            current_step: next_step,
            completed,
            spent_micros: run.spent_micros.saturating_add(step.cost_micros),
            budget_id: run.budget_id.clone(),
        };
        let artifact = records::make_run(
            &payload,
            run.version + 1,
            Some(&run.version_id),
            run.classification,
            self.clock,
            self.schemas,
        )?;
        let stored = self
            .store
            .append_current_resolved(&artifact, self.schemas)?;
        records::parse_run(&stored)
    }

    /// Bricht einen Lauf ab.
    ///
    /// Der Abbruch wird als eigener Zustand geschrieben und nicht durch
    /// Fortschritt ersetzt. Ein abgebrochener Lauf behauptet keine
    /// abgeschlossene Stufe.
    pub fn fail(&self, run: &ProcessRun) -> Result<ProcessRun, ProcessError> {
        if run.state != ProcessState::Running {
            return Ok(run.clone());
        }
        let payload = records::RunPayload {
            run_id: run.run_id.clone(),
            template_id: run.template_id.clone(),
            template_version: run.template_version,
            template_version_id: run.template_version_id.clone(),
            case_id: run.case_id.clone(),
            state: ProcessState::Failed,
            current_step: run.current_step,
            completed: run.completed.clone(),
            spent_micros: run.spent_micros,
            budget_id: run.budget_id.clone(),
        };
        let artifact = records::make_run(
            &payload,
            run.version + 1,
            Some(&run.version_id),
            run.classification,
            self.clock,
            self.schemas,
        )?;
        let stored = self
            .store
            .append_current_resolved(&artifact, self.schemas)?;
        records::parse_run(&stored)
    }

    /// Lädt die Belege einer Stufe.
    fn evidence_artifacts(
        &self,
        evidence: &[VersionId],
    ) -> Result<Vec<crate::core::Artifact>, ProcessError> {
        let mut artifacts = Vec::with_capacity(evidence.len());
        for version in evidence {
            let artifact = self
                .store
                .get(version)?
                .ok_or_else(|| ProcessError::UnknownArtifact(version.clone()))?;
            artifacts.push(artifact);
        }
        Ok(artifacts)
    }

    /// Prüft, ob alle verlangten Nachweise vorliegen.
    fn check_required_evidence(
        &self,
        step: &ProcessStep,
        artifacts: &[crate::core::Artifact],
    ) -> Result<(), ProcessError> {
        for required in &step.required_evidence {
            if !artifacts
                .iter()
                .any(|artifact| artifact.schema_id == *required)
            {
                return Err(ProcessError::MissingEvidence {
                    step_id: step.step_id.clone(),
                    schema_id: required.0.clone(),
                });
            }
        }
        Ok(())
    }

    /// Prüft die Bedingung der Stufe.
    ///
    /// Alle Bedingungen lesen nur Artefakte. Die unabhängige Prüfung
    /// vergleicht die Erzeuger der Belege mit den Erzeugern der vorigen
    /// Stufe: Wer eine Stufe ausgeführt hat, darf sie nicht selbst prüfen.
    fn check_gate(
        &self,
        run: &ProcessRun,
        step: &ProcessStep,
        artifacts: &[crate::core::Artifact],
    ) -> Result<(), ProcessError> {
        match &step.gate {
            StepGate::Open => Ok(()),
            StepGate::IndependentVerification => {
                if artifacts.is_empty() {
                    return Err(ProcessError::GateNotSatisfied {
                        step_id: step.step_id.clone(),
                        reason: "the step needs evidence from an independent instance".into(),
                    });
                }
                // Gesperrt ist jede Instanz, die eine der bisherigen Stufen
                // ausgeführt oder belegt hat. Wer implementiert hat, darf
                // keine spätere Stufe selbst prüfen.
                let mut blocked = BTreeSet::new();
                for previous in &run.completed {
                    blocked.insert(previous.performed_by.id.clone());
                    for version in &previous.evidence {
                        if let Some(artifact) = self.store.get(version)? {
                            blocked.insert(artifact.created_by.id.clone());
                        }
                    }
                }
                let independent = artifacts
                    .iter()
                    .any(|artifact| !blocked.contains(&artifact.created_by.id));
                if !independent {
                    return Err(ProcessError::GateNotSatisfied {
                        step_id: step.step_id.clone(),
                        reason: "the evidence comes from an instance that already performed a step"
                            .into(),
                    });
                }
                Ok(())
            }
            StepGate::HumanDecision => {
                if !artifacts
                    .iter()
                    .any(|artifact| artifact.created_by.actor_type == ActorType::Human)
                {
                    return Err(ProcessError::GateNotSatisfied {
                        step_id: step.step_id.clone(),
                        reason: "the step needs a decision recorded by a human".into(),
                    });
                }
                Ok(())
            }
            StepGate::Evidence { schema_id } => {
                if !artifacts
                    .iter()
                    .any(|artifact| artifact.schema_id == *schema_id)
                {
                    return Err(ProcessError::GateNotSatisfied {
                        step_id: step.step_id.clone(),
                        reason: format!("the step needs an artifact of '{}'", schema_id.0),
                    });
                }
                Ok(())
            }
        }
    }

    /// Prüft das Budget des Laufs.
    ///
    /// Die Grenze stammt aus dem bestehenden Budgetkonzept der kontrollierten
    /// Autonomie. Der Lauf führt nur seine eigene Summe der verbrauchten
    /// Kosten; eine zweite Grenze entsteht dadurch nicht.
    fn check_budget(&self, run: &ProcessRun, step: &ProcessStep) -> Result<(), ProcessError> {
        let Some(budget_id) = &run.budget_id else {
            return Ok(());
        };
        let subject = crate::core::SubjectId(format!("autonomy:budget:{budget_id}"));
        let Some(artifact) = self
            .store
            .current(&subject, &SchemaId(BUDGET_SCHEMA.into()))?
        else {
            return Err(ProcessError::NoBudgetConfigured);
        };
        let limit = artifact
            .payload
            .get("limit")
            .and_then(serde_json::Value::as_u64)
            .ok_or_else(|| invalid("budget artifact has no limit"))?;
        let used = run.spent_micros.saturating_add(step.cost_micros);
        if used > limit {
            return Err(ProcessError::BudgetExceeded {
                budget_id: budget_id.clone(),
                limit,
                used,
            });
        }
        Ok(())
    }

    /// Liest die Vorlage in der Version, mit der der Lauf begonnen hat.
    fn read_template_version(
        &self,
        version_id: &VersionId,
    ) -> Result<ProcessTemplate, ProcessError> {
        let artifact = self
            .store
            .get(version_id)?
            .ok_or_else(|| ProcessError::UnknownTemplate(version_id.0.clone()))?;
        records::parse_template(&artifact)
    }

    /// Liest den Fall, den ein Lauf bearbeitet.
    fn read_case(&self, case_id: &str) -> Result<super::super::BusinessCase, ProcessError> {
        let Some(artifact) = self.store.current(
            &super::super::records::case_subject(case_id),
            &SchemaId(super::super::CASE_SCHEMA.into()),
        )?
        else {
            return Err(ProcessError::UnknownCase(case_id.to_owned()));
        };
        super::super::records::parse_case(&artifact).map_err(|error| match error {
            super::super::OrganisationError::Invalid(message) => invalid(message),
            other => invalid(format!("business case: {other:?}")),
        })
    }
}

/// Prüft einen Entwurf einer Prozessvorlage.
fn validate_template(draft: &ProcessTemplateDraft) -> Result<(), ProcessError> {
    if draft.template_id.trim().is_empty() || draft.template_id.chars().any(char::is_control) {
        return Err(invalid("template id is empty or has control characters"));
    }
    if draft.title.trim().is_empty() || draft.title.chars().any(char::is_control) {
        return Err(invalid("template title is empty or has control characters"));
    }
    if draft.steps.is_empty() {
        return Err(invalid("a process template needs at least one step"));
    }
    if draft.steps.len() > MAX_STEPS {
        return Err(invalid("a process template has too many steps"));
    }
    let mut seen = BTreeSet::new();
    for step in &draft.steps {
        if step.step_id.trim().is_empty() || step.step_id.chars().any(char::is_control) {
            return Err(invalid("step id is empty or has control characters"));
        }
        if !seen.insert(step.step_id.clone()) {
            return Err(invalid("a process template has duplicate step ids"));
        }
        if step.title.trim().is_empty() || step.title.chars().any(char::is_control) {
            return Err(invalid("step title is empty or has control characters"));
        }
        if step.required_evidence.len() > MAX_REQUIRED_EVIDENCE {
            return Err(invalid("a step requires too many evidence contracts"));
        }
        let mut required = BTreeSet::new();
        for schema in &step.required_evidence {
            if !required.insert(schema.0.clone()) {
                return Err(invalid("a step requires the same contract twice"));
            }
        }
    }
    Ok(())
}
