//! Betriebliche Prozessketten im Task-Runtime.
//!
//! Eine Kette verbindet Stufen mit Routen. Das auslösende Ereignis wird als
//! Fall aufgenommen, der Fall trägt die Prozessvorlage, und jede abgeschlossene
//! Stufe wird im Core gegen ihre Bedingung geprüft. Der Host führt keine eigene
//! Prozesslogik: Er nimmt Ereignisse auf, reicht Belege weiter und meldet
//! Ablehnungen, bis die Belege tragen.
//!
//! Eine Stufe wird erst abgeschlossen, wenn ihre Belege die Bedingung erfüllen.
//! Fehlt ein Beleg, etwa eine menschliche Entscheidung, bleibt die Stufe offen
//! und wird bei jeder Runde erneut geprüft. Ein Vorschlag belegt sich nicht
//! selbst: Die Prüfung der Unabhängigkeit bleibt beim Core.

use std::collections::{HashMap, HashSet};

use arcs::core::{Actor, ActorType, Artifact, SchemaId, SystemClock, VersionId};
use arcs::decision::autonomy::Environment;
use arcs::organisation::CaseService;
use arcs::organisation::process::{
    ProcessService, ProcessState, ProcessStep, ProcessTemplate, ProcessTemplateDraft, StepGate,
};
use serde::{Deserialize, Serialize};

use super::config::invalid;
use super::{CompletedTask, ReasoningRoute, TaskRuntime};
use crate::{Host, HostError};

/// Eine betriebliche Prozesskette.
///
/// Die Kette ist eine Betreiberangabe: Sie benennt die Vorlage im Core, die
/// Stufen und die Route, die jede Stufe bearbeitet. Die Prüfung der Stufen
/// bleibt beim Core; der Host kennt keine fachlichen Abläufe.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProcessChain {
    /// Stabile Kennung der Kette.
    pub id: String,
    /// Kennung der Prozessvorlage im Core.
    pub template_id: String,
    /// Kurzer Titel der Kette.
    pub title: String,
    /// Stufen der Kette in Ausführungsreihenfolge.
    pub steps: Vec<ChainStep>,
    /// Angaben zum Fall, an dem die Kette läuft.
    #[serde(default)]
    pub case: CaseSpec,
    /// Budget, das die Kette begrenzt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget_id: Option<String>,
}

/// Eine Stufe einer Prozesskette.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChainStep {
    /// Stabile Kennung der Stufe.
    pub step_id: String,
    /// Kurzer Titel der Stufe.
    pub title: String,
    /// Route, die die Stufe bearbeitet.
    pub route_id: String,
    /// Rolle, die die Stufe verantwortet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role_id: Option<String>,
    /// Umgebung, in der die Stufe wirkt.
    #[serde(default = "default_environment")]
    pub environment: Environment,
    /// Verträge, die als Beleg der Stufe vorliegen müssen.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub required_evidence: Vec<SchemaId>,
    /// Bedingung für den Abschluss der Stufe.
    pub gate: StepGate,
    /// Kosten der Stufe in Mikroeinheiten.
    #[serde(default)]
    pub cost_micros: u64,
}

/// Angaben zum Fall, an dem eine Kette läuft.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CaseSpec {
    /// Feste Fallkennung. Ohne diese Angabe entsteht der Fall aus dem Ereignis.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub case_id: Option<String>,
    /// Titel des Falls. Ohne diese Angabe entsteht der Titel aus dem Ereignis.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Text der aufgenommenen Aussage. Ohne diese Angabe entsteht der Text
    /// aus dem Ereignis.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub statement_text: Option<String>,
}

/// Die Bindung einer Route an ihre Kette, ihre Stufe und den Fall.
///
/// Die Bindung ist der Arbeitsbezug einer Stufe: Sie beantwortet die Frage
/// „zu welcher Kette, welcher Stufe und welchem Fall gehört dieses Ergebnis?"
/// einmalig und verhindert, dass jede Stelle die Ableitung wiederholt.
#[derive(Debug, Clone)]
struct ChainBinding {
    /// Kette, zu der die Route gehört.
    chain: ProcessChain,
    /// Stufe innerhalb der Kette.
    step: ChainStep,
    /// Fall, an dem die Kette läuft.
    case_id: String,
}

/// Das Ergebnis einer Stufe gegenüber der Kette.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProcessStepState {
    /// Die Stufe ist abgeschlossen; die Kette rückt vor.
    Advanced,
    /// Die Stufe war bereits abgeschlossen.
    AlreadyCompleted,
    /// Die Kette ist vollständig durchlaufen.
    Completed,
    /// Die Belege tragen die Bedingung nicht. Die Stufe bleibt offen.
    Refused(String),
}

/// Die Umgebung, in der eine Stufe wirkt, wenn keine genannt ist.
fn default_environment() -> Environment {
    Environment::Development
}

/// Der Fortschritt einer Kette im Journal.
#[derive(Debug, Clone)]
pub struct ChainProgress {
    /// Kennung der Kette.
    pub chain_id: String,
    /// Kennung des Falls.
    pub case_id: String,
    /// Kennung des Laufs im Core.
    pub run_id: String,
    /// Route, die die offene Stufe bearbeitet.
    pub route_id: String,
    /// Kennung der offenen Stufe.
    pub step_id: String,
    /// Auftrag, der die Belege der Stufe liefert.
    pub sequence: u64,
    /// Zustand der Kette.
    pub state: String,
    /// Grund einer Ablehnung.
    pub detail: Option<String>,
}

/// Der sichtbare Stand einer Prozesskette.
#[derive(Debug, Clone, Serialize)]
pub struct ChainStatus {
    /// Kennung der Kette.
    pub chain_id: String,
    /// Kennung des Falls.
    pub case_id: String,
    /// Kennung des Laufs im Core.
    pub run_id: String,
    /// Route, die die offene Stufe bearbeitet.
    pub route_id: String,
    /// Kennung der offenen Stufe.
    pub step_id: String,
    /// Zustand der Kette.
    pub state: String,
    /// Grund einer Ablehnung.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

impl From<&ChainProgress> for ChainStatus {
    fn from(progress: &ChainProgress) -> Self {
        Self {
            chain_id: progress.chain_id.clone(),
            case_id: progress.case_id.clone(),
            run_id: progress.run_id.clone(),
            route_id: progress.route_id.clone(),
            step_id: progress.step_id.clone(),
            state: progress.state.clone(),
            detail: progress.detail.clone(),
        }
    }
}

/// Prüft die Ketten gegen die Routen und die bekannten Schemata.
///
/// Jede Route bearbeitet höchstens eine Stufe. Ein gemeinsamer Bezeichner
/// würde die Nachvollziehbarkeit der Kette aufheben: Ein Beleg dürfte nicht
/// zugleich zwei Stufen belegen.
pub(super) fn validate_chains(
    chains: &[ProcessChain],
    routes: &[ReasoningRoute],
    schemas: &arcs::core::SchemaRegistry,
) -> Result<(), HostError> {
    let route_ids: HashSet<&str> = routes.iter().map(|route| route.id.as_str()).collect();
    let mut chain_ids = HashSet::new();
    let mut claimed: HashMap<&str, &str> = HashMap::new();
    for chain in chains {
        if !super::config::identifier(&chain.id)
            || !super::config::identifier(&chain.template_id)
            || chain.title.trim().is_empty()
            || chain.title.len() > 512
            || !chain_ids.insert(chain.id.as_str())
        {
            return Err(invalid(format!("invalid process chain '{}'", chain.id)));
        }
        if let Some(budget_id) = &chain.budget_id
            && !super::config::identifier(budget_id)
        {
            return Err(invalid(format!(
                "process chain '{}' has an invalid budget identifier",
                chain.id
            )));
        }
        if chain.steps.is_empty() || chain.steps.len() > 64 {
            return Err(invalid(format!(
                "process chain '{}' needs between one and sixty-four steps",
                chain.id
            )));
        }
        let mut step_ids = HashSet::new();
        for step in &chain.steps {
            if !super::config::identifier(&step.step_id)
                || step.title.trim().is_empty()
                || step.title.len() > 512
                || !step_ids.insert(step.step_id.as_str())
            {
                return Err(invalid(format!(
                    "process chain '{}' has an invalid step",
                    chain.id
                )));
            }
            if !route_ids.contains(step.route_id.as_str()) {
                return Err(invalid(format!(
                    "process chain '{}' refers to an unknown route '{}'",
                    chain.id, step.route_id
                )));
            }
            if let Some(previous) = claimed.insert(step.route_id.as_str(), chain.id.as_str()) {
                return Err(invalid(format!(
                    "route '{}' is already bound to process chain '{}'",
                    step.route_id, previous
                )));
            }
            for schema in &step.required_evidence {
                if schemas.get(schema).is_none() {
                    return Err(invalid(format!(
                        "process chain '{}' requires an unknown contract '{}'",
                        chain.id, schema.0
                    )));
                }
            }
        }
    }
    Ok(())
}

/// Schreibt die Vorlagen der Ketten in den Core.
///
/// Die Vorlage wird nur geschrieben, wenn sie fehlt. Eine abweichende Vorlage
/// wird abgewiesen: Ein laufender Prozess bleibt an seine Version gebunden,
/// und ein stilles Überschreiben würde den Nachweis verfälschen.
pub(super) fn publish_chains(host: &Host, chains: &[ProcessChain]) -> Result<(), HostError> {
    let processes = ProcessService::new(host.store(), host.schemas(), &SystemClock);
    for chain in chains {
        let steps: Vec<ProcessStep> = chain
            .steps
            .iter()
            .map(|step| ProcessStep {
                step_id: step.step_id.clone(),
                title: step.title.clone(),
                role_id: step.role_id.clone(),
                environment: step.environment,
                capability: None,
                required_evidence: step.required_evidence.clone(),
                gate: step.gate.clone(),
                cost_micros: step.cost_micros,
            })
            .collect();
        match processes
            .current_template(&chain.template_id)
            .map_err(|error| invalid(format!("process template: {error:?}")))?
        {
            Some(existing) => {
                if !same_template(&existing, &steps) {
                    return Err(invalid(format!(
                        "process template '{}' differs from the configured chain",
                        chain.template_id
                    )));
                }
            }
            None => {
                processes
                    .publish_template(
                        &ProcessTemplateDraft::new(&chain.template_id, &chain.title)
                            .with_steps(steps),
                    )
                    .map_err(|error| invalid(format!("process template: {error:?}")))?;
            }
        }
    }
    Ok(())
}

/// Vergleicht eine gespeicherte Vorlage mit der Betreiberangabe.
fn same_template(existing: &ProcessTemplate, steps: &[ProcessStep]) -> bool {
    existing.steps.len() == steps.len()
        && existing.steps.iter().zip(steps).all(|(left, right)| {
            left.step_id == right.step_id
                && left.required_evidence == right.required_evidence
                && left.gate == right.gate
                && left.cost_micros == right.cost_micros
                && left.environment == right.environment
        })
}

/// Leitet eine stabile Kennung aus beliebigem Text ab.
///
/// Kennungen des Core sind kurze Bezeichner ohne Trennzeichen. Ein
/// deterministischer Hash hält sie eindeutig und wiederholbar, ohne dass der
/// Ausgangstext in der Kennung steht.
fn digest(value: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in value.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")
}

/// Leitet die Fallkennung aus dem Ereignis ab.
///
/// Alle Versionen desselben Ereignisses gehören zu einem Fall. Ohne
/// Ereignis gibt es keinen Fall: Der Host erfindet keinen Vorgang.
fn derive_case_id(input: &Artifact) -> String {
    format!("case-{}", digest(&input.artifact_id.0))
}

/// Leitet die Aussagenkennung aus dem Ereignis ab.
///
/// Die Kennung ist an die Version des Ereignisses gebunden. Ein Neustart
/// nimmt dieselbe Aussage nicht erneut auf.
fn derive_statement_id(input: &Artifact) -> String {
    format!("req-{}", digest(&input.version_id.0))
}

/// Leitet den Titel des Falls aus dem Ereignis ab.
fn derive_title(input: &Artifact) -> String {
    match &input.subject {
        Some(subject) => format!("Fall aus {}", subject.0),
        None => format!("Fall aus {}", input.artifact_id.0),
    }
}

/// Leitet den Text der Aussage aus dem Ereignis ab.
fn derive_statement_text(input: &Artifact) -> String {
    format!(
        "Anforderung aus dem Ereignis {} aufgenommen.",
        input.artifact_id.0
    )
}

/// Sammelt die Belege einer Stufe.
///
/// Belege sind die Vorschläge der Aufgabe, der Nachweis der Aufgabe und die
/// Prüfungen, die zu den Vorschlägen vorliegen. Freigaben zählen mit: Eine
/// menschliche Entscheidung ist ein Beleg, keine bloße Behauptung.
fn step_evidence(host: &Host, completed: &CompletedTask) -> Result<Vec<VersionId>, HostError> {
    let mut evidence = Vec::new();
    for candidate in &completed.candidate_version_ids {
        evidence.push(candidate.clone());
        for stream in [
            format!("verification:{}", candidate.0),
            format!("approval:{}", candidate.0),
        ] {
            if let Some(artifact) = host
                .store()
                .find_by_stream_key(&stream)
                .map_err(HostError::Store)?
            {
                evidence.push(artifact.version_id);
            }
        }
    }
    evidence.push(completed.result_version_id.clone());
    evidence.dedup();
    Ok(evidence)
}

/// Das Ergebnis einer Stufe gegenüber der Kette.
pub(super) struct ProcessOutcome {
    /// Zustand der Stufe.
    pub state: ProcessStepState,
}

impl TaskRuntime {
    /// Die Kette und die Stufe, die eine Route bearbeitet.
    pub(super) fn chain_of(&self, route_id: &str) -> Option<(&ProcessChain, &ChainStep)> {
        let (chain, step) = *self.process_routes.get(route_id)?;
        let chain = &self.config.processes[chain];
        Some((chain, &chain.steps[step]))
    }

    /// Bindet eine Route an ihre Kette, ihre Stufe und den zugehörigen Fall.
    ///
    /// Die Bindung löst die Fallkennung einmal auf: Route, Kette und Fall
    /// hängen zusammen, und keine Stelle muss die Ableitung wiederholen.
    fn binding(&self, route_id: &str, input: &Artifact) -> Option<ChainBinding> {
        let (chain, step) = self.chain_of(route_id)?;
        let case_id = chain
            .case
            .case_id
            .clone()
            .unwrap_or_else(|| derive_case_id(input));
        Some(ChainBinding {
            chain: chain.clone(),
            step: step.clone(),
            case_id,
        })
    }

    /// Nimmt das Ergebnis einer Route als Stufe einer Kette auf.
    ///
    /// Der Aufruf liefert `None`, wenn die Route keiner Kette angehört. Eine
    /// Ablehnung ist kein Fehler des Laufs: Die Stufe bleibt offen, der Auftrag
    /// wird blockiert und bei der nächsten Runde erneut geprüft.
    pub(super) fn advance_process_chain(
        &mut self,
        host: &Host,
        route: &ReasoningRoute,
        input: &Artifact,
        completed: &CompletedTask,
    ) -> Result<Option<ProcessOutcome>, HostError> {
        let Some(binding) = self.binding(&route.id, input) else {
            return Ok(None);
        };
        let state = self.attempt_process_step(&binding, route, input, completed, host)?;
        let progress = self.chain_progress(&binding, completed, &state);
        self.journal.record_process_chain(&progress)?;
        Ok(Some(ProcessOutcome { state }))
    }

    /// Prüft eine Stufe erneut, wenn neue Belege vorliegen.
    ///
    /// Eine Stufe, die eine menschliche Entscheidung oder einen formalen
    /// Nachweis verlangt, ist oft erst später erfüllbar. Der Host prüft
    /// deshalb jede blockierte Stufe erneut, statt sie aufzugeben.
    pub(super) fn reconcile_process_chains(&mut self, host: &Host) -> Result<(), HostError> {
        for progress in self.journal.process_chains()? {
            if progress.state != "blocked" {
                continue;
            }
            let Some(completed) = self.journal.job_result(progress.sequence)? else {
                continue;
            };
            let Some(route) = self
                .config
                .routes
                .iter()
                .find(|route| route.id == progress.route_id)
            else {
                continue;
            };
            let Some(input) = host
                .store()
                .get(&completed.input_version_id)
                .map_err(HostError::Store)?
            else {
                continue;
            };
            let Some(binding) = self.binding(&progress.route_id, &input) else {
                continue;
            };
            let state = self.attempt_process_step(&binding, route, &input, &completed, host)?;
            if matches!(state, ProcessStepState::Refused(_)) {
                continue;
            }
            self.journal.unblock(progress.sequence)?;
            let progress = self.chain_progress(&binding, &completed, &state);
            self.journal.record_process_chain(&progress)?;
        }
        Ok(())
    }

    /// Prüft eine Stufe gegen ihre Bedingung und schließt sie ab.
    fn attempt_process_step(
        &self,
        binding: &ChainBinding,
        route: &ReasoningRoute,
        input: &Artifact,
        completed: &CompletedTask,
        host: &Host,
    ) -> Result<ProcessStepState, HostError> {
        let chain = &binding.chain;
        let step = &binding.step;
        let case_id = binding.case_id.as_str();
        let cases = CaseService::new(host.store(), host.schemas(), &SystemClock);
        let processes = ProcessService::new(host.store(), host.schemas(), &SystemClock);
        let title = chain
            .case
            .title
            .clone()
            .unwrap_or_else(|| derive_title(input));
        let statement_text = chain
            .case
            .statement_text
            .clone()
            .unwrap_or_else(|| derive_statement_text(input));
        if let Err(error) = cases.intake(
            case_id,
            &title,
            &derive_statement_id(input),
            &statement_text,
            input.version_id.clone(),
        ) {
            return Ok(ProcessStepState::Refused(format!(
                "the case does not accept the event: {error:?}"
            )));
        }
        let run =
            match processes.open_run_for_case(&chain.template_id, case_id, chain.budget_id.clone())
            {
                Ok(run) => run,
                Err(error) => {
                    return Ok(ProcessStepState::Refused(format!(
                        "the process run does not start: {error:?}"
                    )));
                }
            };
        let evidence = step_evidence(host, completed)?;
        let actor = Actor {
            actor_type: ActorType::Model,
            id: route.reasoner.adapter_id.0.clone(),
        };
        match processes.complete_step(&run, &step.step_id, evidence, actor) {
            Ok(next) => Ok(if next.state == ProcessState::Completed {
                ProcessStepState::Completed
            } else {
                ProcessStepState::Advanced
            }),
            Err(error) => {
                let already = run
                    .completed
                    .iter()
                    .any(|entry| entry.step_id == step.step_id);
                if already {
                    return Ok(ProcessStepState::AlreadyCompleted);
                }
                Ok(ProcessStepState::Refused(format!(
                    "the step '{}' is refused: {error:?}",
                    step.step_id
                )))
            }
        }
    }

    /// Beschreibt den Fortschritt der Kette.
    ///
    /// Nach einer Annahme zeigt der Fortschritt auf die nächste Stufe. Der
    /// Auftrag, der die Stufe belegt, bleibt der Bezugspunkt der Kette.
    fn chain_progress(
        &self,
        binding: &ChainBinding,
        completed: &CompletedTask,
        state: &ProcessStepState,
    ) -> ChainProgress {
        let chain = &binding.chain;
        let step = &binding.step;
        let case_id = binding.case_id.as_str();
        let run_id = ProcessService::run_id_for_case(&chain.template_id, case_id);
        let (step_id, route_id, status, detail) = match state {
            ProcessStepState::Advanced => {
                let next = chain
                    .steps
                    .iter()
                    .position(|entry| entry.step_id == step.step_id)
                    .and_then(|index| chain.steps.get(index + 1));
                match next {
                    Some(next) => (
                        next.step_id.clone(),
                        next.route_id.clone(),
                        "running".to_owned(),
                        None,
                    ),
                    None => (
                        step.step_id.clone(),
                        step.route_id.clone(),
                        "completed".to_owned(),
                        None,
                    ),
                }
            }
            ProcessStepState::Completed => (
                step.step_id.clone(),
                step.route_id.clone(),
                "completed".to_owned(),
                None,
            ),
            ProcessStepState::AlreadyCompleted => (
                step.step_id.clone(),
                step.route_id.clone(),
                "running".to_owned(),
                None,
            ),
            ProcessStepState::Refused(detail) => (
                step.step_id.clone(),
                step.route_id.clone(),
                "blocked".to_owned(),
                Some(detail.clone()),
            ),
        };
        ChainProgress {
            chain_id: chain.id.clone(),
            case_id: case_id.to_owned(),
            run_id,
            route_id,
            step_id,
            sequence: completed.sequence,
            state: status,
            detail,
        }
    }
}
