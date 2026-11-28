use super::*;

use crate::core::{
    Actor, ActorType, Artifact, Classification, Clock, SchemaId, SchemaRegistry, SubjectId,
    VersionId,
};
use crate::decision::autonomy::{BUDGET_SCHEMA, Environment};
use crate::organisation::{
    CaseDraft, CaseService, CaseStatement, ElementDraft, ElementKind, OrganisationService,
    OrganisationalBudget, StatementKind,
};
use crate::store::SqliteArtifactStore;

struct Time;
impl Clock for Time {
    fn now_rfc3339(&self) -> String {
        "2026-11-28T10:00:00Z".into()
    }
}

fn schemas() -> SchemaRegistry {
    SchemaRegistry::with_bundled_schemas().unwrap()
}

fn store() -> SqliteArtifactStore {
    SqliteArtifactStore::in_memory().unwrap()
}

fn actor(id: &str) -> Actor {
    Actor {
        actor_type: ActorType::Model,
        id: id.to_owned(),
    }
}

fn human(id: &str) -> Actor {
    Actor {
        actor_type: ActorType::Human,
        id: id.to_owned(),
    }
}

/// Legt ein Artefakt an, das als Beleg dienen kann.
fn evidence(
    store: &SqliteArtifactStore,
    schemas: &SchemaRegistry,
    id: &str,
    produced_by: &str,
    actor_type: ActorType,
) -> VersionId {
    let schema = schemas
        .get(&SchemaId("arcs.organisation_element.v1".into()))
        .unwrap();
    let artifact = Artifact {
        artifact_id: crate::core::ArtifactId(id.to_owned()),
        version_id: VersionId(format!("{id}:v1")),
        version: 1,
        artifact_type: schema.artifact_type.clone(),
        schema_id: schema.id.clone(),
        schema_version: schema.version,
        created_at: "2026-11-28T09:00:00Z".into(),
        created_by: Actor {
            actor_type,
            id: produced_by.to_owned(),
        },
        source: crate::core::Source {
            kind: crate::core::SourceKind::Internal,
            reference: id.to_owned(),
        },
        trust: crate::core::Trust {
            level: crate::core::TrustLevel::High,
            source_class: crate::core::SourceClass::System,
        },
        stream_key: id.to_owned(),
        subject: Some(SubjectId(id.to_owned())),
        tags: vec![],
        payload: serde_json::json!({
            "element_id": id,
            "kind": "rule",
            "title": "Beleg",
            "status": "active",
            "policies": ["belegt"]
        }),
        provenance: None,
        security: crate::core::security::SecurityProfile::declared(Classification::Internal),
    };
    store
        .append_current_resolved(&artifact, schemas)
        .unwrap()
        .version_id
}

/// Legt ein Budget im bestehenden Budgetkonzept der Autonomie an.
fn budget(store: &SqliteArtifactStore, schemas: &SchemaRegistry, id: &str, limit: u64) {
    let schema = schemas.get(&SchemaId(BUDGET_SCHEMA.into())).unwrap();
    let artifact = Artifact {
        artifact_id: crate::core::ArtifactId(format!("autonomy:budget:{id}")),
        version_id: VersionId(format!("autonomy:budget:{id}:v1")),
        version: 1,
        artifact_type: schema.artifact_type.clone(),
        schema_id: schema.id.clone(),
        schema_version: schema.version,
        created_at: "2026-11-28T09:00:00Z".into(),
        created_by: Actor {
            actor_type: ActorType::System,
            id: "arcs.autonomy".into(),
        },
        source: crate::core::Source {
            kind: crate::core::SourceKind::Internal,
            reference: format!("autonomy:budget:{id}"),
        },
        trust: crate::core::Trust {
            level: crate::core::TrustLevel::High,
            source_class: crate::core::SourceClass::System,
        },
        stream_key: format!("autonomy:budget:{id}"),
        subject: Some(SubjectId(format!("autonomy:budget:{id}"))),
        tags: vec![],
        payload: serde_json::json!({
            "budget_id": id,
            "currency": "EUR",
            "limit": limit,
            "spent": 0
        }),
        provenance: None,
        security: crate::core::security::SecurityProfile::declared(Classification::Internal),
    };
    store.append_current_resolved(&artifact, schemas).unwrap();
}

fn step(step_id: &str, gate: StepGate) -> ProcessStep {
    ProcessStep {
        step_id: step_id.to_owned(),
        title: format!("Stufe {step_id}"),
        role_id: None,
        environment: Environment::Development,
        capability: None,
        required_evidence: Vec::new(),
        gate,
        cost_micros: 0,
    }
}

fn with_cost(mut step: ProcessStep, cost: u64) -> ProcessStep {
    step.cost_micros = cost;
    step
}

/// Legt einen planungsreifen Fall an.
fn ready_case(store: &SqliteArtifactStore, schemas: &SchemaRegistry, case_id: &str) {
    let version = evidence(
        store,
        schemas,
        "beleg-1",
        "arcs.adapter-host",
        ActorType::System,
    );
    let cases = CaseService::new(store, schemas, &Time);
    cases
        .open(&CaseDraft::new(case_id, "Kundenauftrag"))
        .unwrap();
    let current = cases.current(case_id).unwrap().unwrap();
    cases
        .add_statement(
            &current,
            CaseStatement::new("r-1", StatementKind::Requirement, "Lieferung bis Freitag")
                .with_evidence([version]),
        )
        .unwrap();
}

#[test]
fn a_template_is_stored_as_a_versioned_core_artifact() {
    let store = store();
    let schemas = schemas();
    let service = ProcessService::new(&store, &schemas, &Time);

    let template = service
        .publish_template(
            &ProcessTemplateDraft::new("kette-1", "Fehlerbehandlung")
                .with_steps([step("untersuchen", StepGate::Open)]),
        )
        .unwrap();
    assert_eq!(template.version, 1);
    assert_eq!(template.steps.len(), 1);

    let stored = store
        .current(
            &SubjectId("process-template:kette-1".into()),
            &SchemaId(TEMPLATE_SCHEMA.into()),
        )
        .unwrap()
        .unwrap();
    assert_eq!(stored.schema_id.0, TEMPLATE_SCHEMA);
}

#[test]
fn a_run_is_opened_for_a_case_without_a_known_run_id() {
    let store = store();
    let schemas = schemas();
    let service = ProcessService::new(&store, &schemas, &Time);
    ready_case(&store, &schemas, "fall-20");

    service
        .publish_template(
            &ProcessTemplateDraft::new("kette-20", "Fehlerbehandlung")
                .with_steps([step("untersuchen", StepGate::Open)]),
        )
        .unwrap();

    let run = service
        .open_run_for_case("kette-20", "fall-20", None)
        .unwrap();
    assert_eq!(run.case_id, "fall-20");
    assert_eq!(
        run.run_id,
        ProcessService::run_id_for_case("kette-20", "fall-20")
    );
    // Ein Neustart öffnet keinen zweiten Lauf.
    let again = service
        .open_run_for_case("kette-20", "fall-20", None)
        .unwrap();
    assert_eq!(again.version_id, run.version_id);
    assert_eq!(service.history(&run.run_id).unwrap().len(), 1);
}

#[test]
fn a_case_that_is_not_ready_blocks_the_run_of_its_chain() {
    let store = store();
    let schemas = schemas();
    let service = ProcessService::new(&store, &schemas, &Time);
    let cases = CaseService::new(&store, &schemas, &Time);

    service
        .publish_template(
            &ProcessTemplateDraft::new("kette-21", "Fehlerbehandlung")
                .with_steps([step("untersuchen", StepGate::Open)]),
        )
        .unwrap();
    cases
        .open(&CaseDraft::new("fall-21", "Kundenauftrag"))
        .unwrap();
    let current = cases.current("fall-21").unwrap().unwrap();
    cases
        .add_statement(
            &current,
            CaseStatement::new("q-1", StatementKind::OpenQuestion, "Welche Menge?"),
        )
        .unwrap();

    let error = service
        .open_run_for_case("kette-21", "fall-21", None)
        .unwrap_err();
    assert!(matches!(error, ProcessError::CaseNotReady(_)));
    assert!(
        service
            .current_run(&ProcessService::run_id_for_case("kette-21", "fall-21"))
            .unwrap()
            .is_none()
    );
}

#[test]
fn a_template_without_steps_is_rejected() {
    let store = store();
    let schemas = schemas();
    let service = ProcessService::new(&store, &schemas, &Time);

    assert!(matches!(
        service
            .publish_template(&ProcessTemplateDraft::new("kette-2", "Leer"))
            .unwrap_err(),
        ProcessError::Invalid(_)
    ));
}

#[test]
fn a_run_cannot_start_for_a_case_with_open_questions() {
    let store = store();
    let schemas = schemas();
    let service = ProcessService::new(&store, &schemas, &Time);
    let cases = CaseService::new(&store, &schemas, &Time);

    service
        .publish_template(
            &ProcessTemplateDraft::new("kette-3", "Fehlerbehandlung")
                .with_steps([step("untersuchen", StepGate::Open)]),
        )
        .unwrap();
    cases
        .open(&CaseDraft::new("fall-1", "Kundenauftrag"))
        .unwrap();
    let current = cases.current("fall-1").unwrap().unwrap();
    cases
        .add_statement(
            &current,
            CaseStatement::new("q-1", StatementKind::OpenQuestion, "Welche Menge?"),
        )
        .unwrap();

    let error = service
        .open_run("kette-3", "lauf-1", "fall-1", None)
        .unwrap_err();
    assert!(matches!(error, ProcessError::CaseNotReady(_)));
    assert!(service.current_run("lauf-1").unwrap().is_none());
}

#[test]
fn a_run_walks_through_its_steps() {
    let store = store();
    let schemas = schemas();
    let service = ProcessService::new(&store, &schemas, &Time);
    ready_case(&store, &schemas, "fall-2");

    service
        .publish_template(
            &ProcessTemplateDraft::new("kette-4", "Fehlerbehandlung").with_steps([
                step("untersuchen", StepGate::Open),
                step("umsetzen", StepGate::Open),
            ]),
        )
        .unwrap();

    let run = service
        .open_run("kette-4", "lauf-2", "fall-2", None)
        .unwrap();
    assert_eq!(run.current_step, 0);
    assert_eq!(run.state, ProcessState::Running);

    let run = service
        .complete_step(&run, "untersuchen", vec![], actor("arcs.agent-a"))
        .unwrap();
    assert_eq!(run.current_step, 1);
    assert_eq!(run.completed.len(), 1);

    let run = service
        .complete_step(&run, "umsetzen", vec![], actor("arcs.agent-a"))
        .unwrap();
    assert_eq!(run.state, ProcessState::Completed);
    assert_eq!(run.completed.len(), 2);
}

#[test]
fn a_step_must_be_the_current_one() {
    let store = store();
    let schemas = schemas();
    let service = ProcessService::new(&store, &schemas, &Time);
    ready_case(&store, &schemas, "fall-3");

    service
        .publish_template(
            &ProcessTemplateDraft::new("kette-5", "Fehlerbehandlung").with_steps([
                step("untersuchen", StepGate::Open),
                step("umsetzen", StepGate::Open),
            ]),
        )
        .unwrap();
    let run = service
        .open_run("kette-5", "lauf-3", "fall-3", None)
        .unwrap();

    let error = service
        .complete_step(&run, "umsetzen", vec![], actor("arcs.agent-a"))
        .unwrap_err();
    assert!(matches!(error, ProcessError::WrongStep { .. }));
}

#[test]
fn a_missing_contract_is_refused() {
    let store = store();
    let schemas = schemas();
    let service = ProcessService::new(&store, &schemas, &Time);
    ready_case(&store, &schemas, "fall-4");

    let mut required = step("pruefen", StepGate::Open);
    required.required_evidence = vec![SchemaId("arcs.verification_report.v1".into())];
    service
        .publish_template(
            &ProcessTemplateDraft::new("kette-6", "Fehlerbehandlung").with_steps([required]),
        )
        .unwrap();

    let run = service
        .open_run("kette-6", "lauf-4", "fall-4", None)
        .unwrap();
    let error = service
        .complete_step(&run, "pruefen", vec![], actor("arcs.agent-a"))
        .unwrap_err();
    assert!(matches!(error, ProcessError::MissingEvidence { .. }));
}

#[test]
fn a_proposal_does_not_verify_itself() {
    let store = store();
    let schemas = schemas();
    let service = ProcessService::new(&store, &schemas, &Time);
    ready_case(&store, &schemas, "fall-5");

    service
        .publish_template(
            &ProcessTemplateDraft::new("kette-7", "Fehlerbehandlung").with_steps([
                step("vorschlagen", StepGate::Open),
                step("pruefen", StepGate::IndependentVerification),
            ]),
        )
        .unwrap();
    let run = service
        .open_run("kette-7", "lauf-5", "fall-5", None)
        .unwrap();

    // Der Vorschlag stammt von einem Modell.
    let proposal = evidence(
        &store,
        &schemas,
        "vorschlag-1",
        "arcs.modell-a",
        ActorType::Model,
    );
    let run = service
        .complete_step(
            &run,
            "vorschlagen",
            vec![proposal.clone()],
            actor("arcs.modell-a"),
        )
        .unwrap();

    // Dieselbe Instanz darf die Prüfung nicht selbst durchführen.
    let same = evidence(
        &store,
        &schemas,
        "pruefung-1",
        "arcs.modell-a",
        ActorType::Model,
    );
    let error = service
        .complete_step(&run, "pruefen", vec![same], actor("arcs.modell-a"))
        .unwrap_err();
    assert!(matches!(error, ProcessError::GateNotSatisfied { .. }));

    // Eine andere Instanz darf sie.
    let other = evidence(
        &store,
        &schemas,
        "pruefung-2",
        "arcs.modell-b",
        ActorType::Model,
    );
    let run = service
        .complete_step(&run, "pruefen", vec![other], actor("arcs.modell-b"))
        .unwrap();
    assert_eq!(run.state, ProcessState::Completed);
}

#[test]
fn an_instance_that_worked_before_may_not_verify_later() {
    let store = store();
    let schemas = schemas();
    let service = ProcessService::new(&store, &schemas, &Time);
    ready_case(&store, &schemas, "fall-5b");

    service
        .publish_template(
            &ProcessTemplateDraft::new("kette-7b", "Fehlerbehandlung").with_steps([
                step("vorschlagen", StepGate::Open),
                step("pruefen", StepGate::IndependentVerification),
                step("veroeffentlichen", StepGate::IndependentVerification),
            ]),
        )
        .unwrap();
    let run = service
        .open_run("kette-7b", "lauf-5b", "fall-5b", None)
        .unwrap();

    let proposal = evidence(
        &store,
        &schemas,
        "vorschlag-1b",
        "arcs.modell-a",
        ActorType::Model,
    );
    let run = service
        .complete_step(&run, "vorschlagen", vec![proposal], actor("arcs.modell-a"))
        .unwrap();
    let check = evidence(
        &store,
        &schemas,
        "pruefung-1b",
        "arcs.modell-b",
        ActorType::Model,
    );
    let run = service
        .complete_step(&run, "pruefen", vec![check], actor("arcs.modell-b"))
        .unwrap();

    // Das Modell, das den Vorschlag gemacht hat, darf die Veroeffentlichung
    // nicht selbst pruefen, auch wenn es die vorige Stufe nicht beruehrt hat.
    let release = evidence(
        &store,
        &schemas,
        "release-1b",
        "arcs.modell-a",
        ActorType::Model,
    );
    let error = service
        .complete_step(
            &run,
            "veroeffentlichen",
            vec![release],
            actor("arcs.modell-a"),
        )
        .unwrap_err();
    assert!(matches!(error, ProcessError::GateNotSatisfied { .. }));
}

#[test]
fn a_step_that_needs_a_human_finds_no_human() {
    let store = store();
    let schemas = schemas();
    let service = ProcessService::new(&store, &schemas, &Time);
    ready_case(&store, &schemas, "fall-6");

    service
        .publish_template(
            &ProcessTemplateDraft::new("kette-8", "Fehlerbehandlung")
                .with_steps([step("freigeben", StepGate::HumanDecision)]),
        )
        .unwrap();
    let run = service
        .open_run("kette-8", "lauf-6", "fall-6", None)
        .unwrap();

    let machine = evidence(
        &store,
        &schemas,
        "automatik-1",
        "arcs.modell-a",
        ActorType::Model,
    );
    let error = service
        .complete_step(&run, "freigeben", vec![machine], actor("arcs.modell-a"))
        .unwrap_err();
    assert!(matches!(error, ProcessError::GateNotSatisfied { .. }));

    let person = evidence(
        &store,
        &schemas,
        "entscheidung-1",
        "operatorin",
        ActorType::Human,
    );
    let run = service
        .complete_step(&run, "freigeben", vec![person], human("operatorin"))
        .unwrap();
    assert_eq!(run.state, ProcessState::Completed);
}

#[test]
fn a_step_can_require_a_named_contract() {
    let store = store();
    let schemas = schemas();
    let service = ProcessService::new(&store, &schemas, &Time);
    ready_case(&store, &schemas, "fall-7");

    service
        .publish_template(
            &ProcessTemplateDraft::new("kette-9", "Fehlerbehandlung").with_steps([step(
                "nachweisen",
                StepGate::Evidence {
                    schema_id: SchemaId("arcs.formal_verification_report.v1".into()),
                },
            )]),
        )
        .unwrap();
    let run = service
        .open_run("kette-9", "lauf-7", "fall-7", None)
        .unwrap();

    let wrong = evidence(
        &store,
        &schemas,
        "anders-1",
        "arcs.modell-a",
        ActorType::Model,
    );
    let error = service
        .complete_step(&run, "nachweisen", vec![wrong], actor("arcs.modell-a"))
        .unwrap_err();
    assert!(matches!(error, ProcessError::GateNotSatisfied { .. }));
}

#[test]
fn a_budget_overrun_blocks_the_step() {
    let store = store();
    let schemas = schemas();
    let service = ProcessService::new(&store, &schemas, &Time);
    ready_case(&store, &schemas, "fall-8");
    budget(&store, &schemas, "budget-prozess", 100);

    service
        .publish_template(
            &ProcessTemplateDraft::new("kette-10", "Fehlerbehandlung").with_steps([
                with_cost(step("untersuchen", StepGate::Open), 60),
                with_cost(step("umsetzen", StepGate::Open), 60),
            ]),
        )
        .unwrap();
    let run = service
        .open_run(
            "kette-10",
            "lauf-8",
            "fall-8",
            Some("budget-prozess".into()),
        )
        .unwrap();

    let run = service
        .complete_step(&run, "untersuchen", vec![], actor("arcs.agent-a"))
        .unwrap();
    assert_eq!(run.spent_micros, 60);

    let error = service
        .complete_step(&run, "umsetzen", vec![], actor("arcs.agent-a"))
        .unwrap_err();
    assert!(matches!(
        error,
        ProcessError::BudgetExceeded {
            limit: 100,
            used: 120,
            ..
        }
    ));
}

#[test]
fn a_run_without_a_budget_is_not_blocked_by_one() {
    let store = store();
    let schemas = schemas();
    let service = ProcessService::new(&store, &schemas, &Time);
    ready_case(&store, &schemas, "fall-9");

    service
        .publish_template(
            &ProcessTemplateDraft::new("kette-11", "Fehlerbehandlung")
                .with_steps([with_cost(step("umsetzen", StepGate::Open), 1_000)]),
        )
        .unwrap();
    let run = service
        .open_run("kette-11", "lauf-9", "fall-9", None)
        .unwrap();
    let run = service
        .complete_step(&run, "umsetzen", vec![], actor("arcs.agent-a"))
        .unwrap();
    assert_eq!(run.state, ProcessState::Completed);
}

#[test]
fn a_run_keeps_its_history() {
    let store = store();
    let schemas = schemas();
    let service = ProcessService::new(&store, &schemas, &Time);
    ready_case(&store, &schemas, "fall-10");

    service
        .publish_template(
            &ProcessTemplateDraft::new("kette-12", "Fehlerbehandlung")
                .with_steps([step("untersuchen", StepGate::Open)]),
        )
        .unwrap();
    let run = service
        .open_run("kette-12", "lauf-10", "fall-10", None)
        .unwrap();
    service
        .complete_step(&run, "untersuchen", vec![], actor("arcs.agent-a"))
        .unwrap();

    let history = service.history("lauf-10").unwrap();
    assert_eq!(history.len(), 2);
    assert_eq!(history[0].state, ProcessState::Running);
    assert_eq!(history[1].state, ProcessState::Completed);
}

#[test]
fn a_changed_template_does_not_change_a_running_process() {
    let store = store();
    let schemas = schemas();
    let service = ProcessService::new(&store, &schemas, &Time);
    ready_case(&store, &schemas, "fall-11");

    service
        .publish_template(
            &ProcessTemplateDraft::new("kette-13", "Fehlerbehandlung").with_steps([
                step("untersuchen", StepGate::Open),
                step("umsetzen", StepGate::Open),
            ]),
        )
        .unwrap();
    let run = service
        .open_run("kette-13", "lauf-11", "fall-11", None)
        .unwrap();

    // Die Vorlage wird geändert, während der Lauf läuft.
    service
        .publish_template(
            &ProcessTemplateDraft::new("kette-13", "Fehlerbehandlung")
                .with_steps([step("anders", StepGate::Open)]),
        )
        .unwrap();

    let run = service
        .complete_step(&run, "untersuchen", vec![], actor("arcs.agent-a"))
        .unwrap();
    assert_eq!(run.completed[0].step_id, "untersuchen");
}

#[test]
fn an_aborted_run_claims_no_completed_step() {
    let store = store();
    let schemas = schemas();
    let service = ProcessService::new(&store, &schemas, &Time);
    ready_case(&store, &schemas, "fall-12");

    service
        .publish_template(
            &ProcessTemplateDraft::new("kette-14", "Fehlerbehandlung")
                .with_steps([step("untersuchen", StepGate::Open)]),
        )
        .unwrap();
    let run = service
        .open_run("kette-14", "lauf-12", "fall-12", None)
        .unwrap();
    let run = service.fail(&run).unwrap();

    assert_eq!(run.state, ProcessState::Failed);
    assert!(run.completed.is_empty());
    assert_eq!(run.current_step, 0);
}

#[test]
fn a_run_refers_to_existing_elements_of_the_organisation() {
    let store = store();
    let schemas = schemas();
    let service = ProcessService::new(&store, &schemas, &Time);
    let organisation = OrganisationService::new(&store, &schemas, &Time);
    ready_case(&store, &schemas, "fall-13");

    organisation
        .publish(
            &ElementDraft::new("rolle-1", ElementKind::Role, "Umsetzung")
                .with_responsibilities(["Umsetzung"]),
        )
        .unwrap();

    let mut with_role = step("umsetzen", StepGate::Open);
    with_role.role_id = Some("rolle-1".into());
    service
        .publish_template(
            &ProcessTemplateDraft::new("kette-15", "Fehlerbehandlung").with_steps([with_role]),
        )
        .unwrap();
    let run = service
        .open_run("kette-15", "lauf-13", "fall-13", None)
        .unwrap();
    assert_eq!(run.state, ProcessState::Running);
}

#[test]
fn a_case_budget_is_named_but_enforced_by_the_existing_budget() {
    // Der Fall beschreibt nur die Grenze; die Durchsetzung bleibt beim
    // Budgetkonzept der kontrollierten Autonomie.
    let store = store();
    let schemas = schemas();
    let cases = CaseService::new(&store, &schemas, &Time);
    let organisation = OrganisationService::new(&store, &schemas, &Time);

    organisation
        .publish(
            &ElementDraft::new("budget-1", ElementKind::Budget, "Kosten").with_budget(
                OrganisationalBudget {
                    budget_id: "budget-kosten".into(),
                    currency: "EUR".into(),
                    limit: 500,
                },
            ),
        )
        .unwrap();

    cases
        .open(
            &CaseDraft::new("fall-14", "Kundenauftrag").with_budget(OrganisationalBudget {
                budget_id: "budget-kosten".into(),
                currency: "EUR".into(),
                limit: 500,
            }),
        )
        .unwrap();
    let case = cases.current("fall-14").unwrap().unwrap();
    assert_eq!(case.budget.unwrap().limit, 500);
}
