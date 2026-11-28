use super::*;

use crate::core::{Artifact, Classification, Clock, SchemaRegistry, SubjectId, VersionId};
use crate::store::SqliteArtifactStore;

struct Time;
impl Clock for Time {
    fn now_rfc3339(&self) -> String {
        "2026-11-28T09:00:00Z".into()
    }
}

fn schemas() -> SchemaRegistry {
    SchemaRegistry::with_bundled_schemas().unwrap()
}

fn store() -> SqliteArtifactStore {
    SqliteArtifactStore::in_memory().unwrap()
}

/// Legt ein Artefakt an, das als Beleg dienen kann.
fn evidence(store: &SqliteArtifactStore, schemas: &SchemaRegistry, id: &str) -> VersionId {
    let schema = schemas
        .get(&crate::core::SchemaId(
            "arcs.organisation_element.v1".into(),
        ))
        .unwrap();
    let artifact = Artifact {
        artifact_id: crate::core::ArtifactId(id.to_owned()),
        version_id: VersionId(format!("{id}:v1")),
        version: 1,
        artifact_type: schema.artifact_type.clone(),
        schema_id: schema.id.clone(),
        schema_version: schema.version,
        created_at: "2026-11-28T08:00:00Z".into(),
        created_by: crate::core::Actor {
            actor_type: crate::core::ActorType::System,
            id: "arcs.test".into(),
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
    let stored = store.append_current_resolved(&artifact, schemas).unwrap();
    stored.version_id
}

fn organisation<'a>(
    store: &'a SqliteArtifactStore,
    schemas: &'a SchemaRegistry,
) -> OrganisationService<'a> {
    OrganisationService::new(store, schemas, &Time)
}

fn cases<'a>(store: &'a SqliteArtifactStore, schemas: &'a SchemaRegistry) -> CaseService<'a> {
    CaseService::new(store, schemas, &Time)
}

fn role(id: &str, parent: Option<&str>) -> ElementDraft {
    let draft = ElementDraft::new(id, ElementKind::Role, format!("Rolle {id}"))
        .with_responsibilities(["Fachliche Zustaendigkeit"]);
    match parent {
        Some(parent) => draft.with_parent(parent),
        None => draft,
    }
}

#[test]
fn an_element_is_stored_as_a_versioned_core_artifact() {
    let store = store();
    let schemas = schemas();
    let service = organisation(&store, &schemas);

    let element = service
        .publish(
            &ElementDraft::new("ziel-1", ElementKind::Objective, "Wachstum")
                .with_goals(["Umsatz steigern"]),
        )
        .unwrap();
    assert_eq!(element.version, 1);
    assert_eq!(element.kind, ElementKind::Objective);
    assert_eq!(element.status, ElementStatus::Active);

    let stored = store
        .current(
            &SubjectId("organisation:ziel-1".into()),
            &crate::core::SchemaId(ELEMENT_SCHEMA.into()),
        )
        .unwrap()
        .unwrap();
    assert_eq!(stored.schema_id.0, ELEMENT_SCHEMA);
    assert_eq!(stored.created_by.id, PUBLISHER);
}

#[test]
fn a_changed_element_keeps_its_history() {
    let store = store();
    let schemas = schemas();
    let service = organisation(&store, &schemas);

    service
        .publish(
            &ElementDraft::new("rolle-1", ElementKind::Role, "Entwicklung")
                .with_responsibilities(["Entwicklung"]),
        )
        .unwrap();
    let second = service
        .publish(
            &ElementDraft::new("rolle-1", ElementKind::Role, "Entwicklung")
                .with_responsibilities(["Entwicklung", "Betrieb"]),
        )
        .unwrap();
    assert_eq!(second.version, 2);
    assert_eq!(second.responsibilities.len(), 2);

    let history = service.history("rolle-1").unwrap();
    assert_eq!(history.len(), 2);
    assert_eq!(history[0].responsibilities.len(), 1);
}

#[test]
fn an_incomplete_element_is_rejected_and_writes_nothing() {
    let store = store();
    let schemas = schemas();
    let service = organisation(&store, &schemas);

    // Ein Ziel ohne Zielangabe ist kein Ziel.
    let error = service
        .publish(&ElementDraft::new(
            "ziel-2",
            ElementKind::Objective,
            "Wachstum",
        ))
        .unwrap_err();
    assert!(matches!(error, OrganisationError::Invalid(_)));
    assert!(service.current("ziel-2").unwrap().is_none());
}

#[test]
fn a_budget_element_needs_a_budget() {
    let store = store();
    let schemas = schemas();
    let service = organisation(&store, &schemas);

    assert!(matches!(
        service
            .publish(&ElementDraft::new(
                "budget-1",
                ElementKind::Budget,
                "Kosten"
            ))
            .unwrap_err(),
        OrganisationError::Invalid(_)
    ));

    let element = service
        .publish(
            &ElementDraft::new("budget-1", ElementKind::Budget, "Kosten").with_budget(
                OrganisationalBudget {
                    budget_id: "budget-kosten".into(),
                    currency: "EUR".into(),
                    limit: 5_000,
                },
            ),
        )
        .unwrap();
    assert_eq!(element.budget.unwrap().limit, 5_000);
}

#[test]
fn an_element_with_an_unknown_parent_is_rejected() {
    let store = store();
    let schemas = schemas();
    let service = organisation(&store, &schemas);

    let error = service
        .publish(&role("rolle-2", Some("gibt-es-nicht")))
        .unwrap_err();
    assert!(matches!(error, OrganisationError::UnknownElement(_)));
}

#[test]
fn the_decision_authority_is_resolved_along_the_hierarchy() {
    let store = store();
    let schemas = schemas();
    let service = organisation(&store, &schemas);

    service
        .publish(
            &ElementDraft::new("chef", ElementKind::DecisionAuthority, "Chef")
                .with_decision_authority("chef"),
        )
        .unwrap();
    service.publish(&role("leitung", Some("chef"))).unwrap();
    service
        .publish(&role("ausfuehrung", Some("leitung")))
        .unwrap();

    assert_eq!(
        service.resolve_authority("ausfuehrung").unwrap(),
        Some("chef".to_owned())
    );
    assert_eq!(
        service.resolve_authority("leitung").unwrap(),
        Some("chef".to_owned())
    );
}

#[test]
fn an_element_without_an_authority_decides_nothing() {
    let store = store();
    let schemas = schemas();
    let service = organisation(&store, &schemas);

    service.publish(&role("frei", None)).unwrap();
    assert_eq!(service.resolve_authority("frei").unwrap(), None);
}

#[test]
fn an_ancestry_cycle_is_refused() {
    let store = store();
    let schemas = schemas();
    let service = organisation(&store, &schemas);

    // Der Zyklus entsteht erst, wenn beide Instanzen existieren.
    service.publish(&role("a", None)).unwrap();
    service.publish(&role("b", Some("a"))).unwrap();
    service.publish(&role("a", Some("b"))).unwrap();

    let error = service.resolve_authority("a").unwrap_err();
    assert!(matches!(error, OrganisationError::Invalid(_)));
}

#[test]
fn the_effective_budget_comes_from_the_nearest_ancestor() {
    let store = store();
    let schemas = schemas();
    let service = organisation(&store, &schemas);

    service
        .publish(
            &ElementDraft::new("budget-2", ElementKind::Budget, "Kosten").with_budget(
                OrganisationalBudget {
                    budget_id: "budget-kosten".into(),
                    currency: "EUR".into(),
                    limit: 1_000,
                },
            ),
        )
        .unwrap();
    service.publish(&role("unter", Some("budget-2"))).unwrap();

    let budget = service.effective_budget("unter").unwrap().unwrap();
    assert_eq!(budget.limit, 1_000);
    assert_eq!(
        service.effective_budget("budget-2").unwrap().unwrap().limit,
        1_000
    );
}

#[test]
fn a_confirmed_requirement_needs_evidence() {
    let store = store();
    let schemas = schemas();
    let service = cases(&store, &schemas);

    service
        .open(&CaseDraft::new("fall-1", "Kundenauftrag"))
        .unwrap();
    let current = service.current("fall-1").unwrap().unwrap();

    let error = service
        .add_statement(
            &current,
            CaseStatement::new("r-1", StatementKind::Requirement, "Lieferung bis Freitag"),
        )
        .unwrap_err();
    assert!(matches!(error, OrganisationError::Invalid(_)));

    // Der abgelehnte Eintrag steht nicht im Register.
    let current = service.current("fall-1").unwrap().unwrap();
    assert!(current.statements.is_empty());
}

#[test]
fn a_hypothesis_needs_a_derivation() {
    let store = store();
    let schemas = schemas();
    let service = cases(&store, &schemas);

    service
        .open(&CaseDraft::new("fall-2", "Kundenauftrag"))
        .unwrap();
    let current = service.current("fall-2").unwrap().unwrap();

    assert!(matches!(
        service
            .add_statement(
                &current,
                CaseStatement::new("h-1", StatementKind::Hypothesis, "Kunde braucht Expres")
            )
            .unwrap_err(),
        OrganisationError::Invalid(_)
    ));
}

#[test]
fn an_assumption_may_not_carry_evidence() {
    let store = store();
    let schemas = schemas();
    let service = cases(&store, &schemas);
    let version = evidence(&store, &schemas, "beleg-1");

    service
        .open(&CaseDraft::new("fall-3", "Kundenauftrag"))
        .unwrap();
    let current = service.current("fall-3").unwrap().unwrap();

    assert!(matches!(
        service
            .add_statement(
                &current,
                CaseStatement::new("a-1", StatementKind::Assumption, "Preis ist fix")
                    .with_evidence([version])
            )
            .unwrap_err(),
        OrganisationError::Invalid(_)
    ));
}

#[test]
fn the_register_separates_requirements_assumptions_hypotheses_and_questions() {
    let store = store();
    let schemas = schemas();
    let service = cases(&store, &schemas);
    let version = evidence(&store, &schemas, "beleg-2");

    service
        .open(&CaseDraft::new("fall-4", "Kundenauftrag"))
        .unwrap();
    let mut current = service.current("fall-4").unwrap().unwrap();
    current = service
        .add_statement(
            &current,
            CaseStatement::new("r-1", StatementKind::Requirement, "Lieferung bis Freitag")
                .with_evidence([version.clone()]),
        )
        .unwrap();
    current = service
        .add_statement(
            &current,
            CaseStatement::new("a-1", StatementKind::Assumption, "Preis ist fix"),
        )
        .unwrap();
    current = service
        .add_statement(
            &current,
            CaseStatement::new("h-1", StatementKind::Hypothesis, "Expres ist noetig")
                .with_derived_from(["r-1"]),
        )
        .unwrap();
    current = service
        .add_statement(
            &current,
            CaseStatement::new("q-1", StatementKind::OpenQuestion, "Welche Menge?"),
        )
        .unwrap();

    let assessment = service.assess(&current);
    assert_eq!(assessment.confirmed, vec!["r-1".to_owned()]);
    assert_eq!(assessment.assumptions, vec!["a-1".to_owned()]);
    assert_eq!(assessment.hypotheses, vec!["h-1".to_owned()]);
    assert_eq!(assessment.open_questions, vec!["q-1".to_owned()]);
    assert_eq!(assessment.missing_requirements, vec!["q-1".to_owned()]);
    assert!(!assessment.ready_for_planning);
    assert_eq!(assessment.state, CaseState::Clarifying);
}

#[test]
fn an_answered_question_unblocks_the_planning() {
    let store = store();
    let schemas = schemas();
    let service = cases(&store, &schemas);
    let version = evidence(&store, &schemas, "beleg-3");

    service
        .open(&CaseDraft::new("fall-5", "Kundenauftrag"))
        .unwrap();
    let mut current = service.current("fall-5").unwrap().unwrap();
    current = service
        .add_statement(
            &current,
            CaseStatement::new("q-1", StatementKind::OpenQuestion, "Welche Menge?"),
        )
        .unwrap();
    current = service
        .add_statement(
            &current,
            CaseStatement::new("r-1", StatementKind::Requirement, "Menge ist 100 Stueck")
                .with_evidence([version])
                .with_answers(["q-1"]),
        )
        .unwrap();

    let assessment = service.assess(&current);
    assert!(assessment.open_questions.is_empty());
    assert_eq!(assessment.answered_questions, vec!["q-1".to_owned()]);
    assert!(assessment.ready_for_planning);
    assert_eq!(assessment.state, CaseState::Ready);
}

#[test]
fn a_case_with_open_questions_cannot_become_ready() {
    let store = store();
    let schemas = schemas();
    let service = cases(&store, &schemas);

    service
        .open(&CaseDraft::new("fall-6", "Kundenauftrag"))
        .unwrap();
    let mut current = service.current("fall-6").unwrap().unwrap();
    current = service
        .add_statement(
            &current,
            CaseStatement::new("q-1", StatementKind::OpenQuestion, "Welche Menge?"),
        )
        .unwrap();

    let error = service.set_state(&current, CaseState::Ready).unwrap_err();
    assert!(matches!(error, OrganisationError::Invalid(_)));
    assert_eq!(
        service.current("fall-6").unwrap().unwrap().state,
        CaseState::Intake
    );
}

#[test]
fn a_case_without_requirements_is_not_ready_for_planning() {
    let store = store();
    let schemas = schemas();
    let service = cases(&store, &schemas);

    service
        .open(&CaseDraft::new("fall-7", "Kundenauftrag"))
        .unwrap();
    let current = service.current("fall-7").unwrap().unwrap();

    let assessment = service.assess(&current);
    assert!(!assessment.ready_for_planning);
    assert_eq!(assessment.state, CaseState::Intake);
    assert!(matches!(
        service.set_state(&current, CaseState::Ready).unwrap_err(),
        OrganisationError::Invalid(_)
    ));
}

#[test]
fn a_case_may_only_reference_existing_elements() {
    let store = store();
    let schemas = schemas();
    let service = cases(&store, &schemas);

    let error = service
        .open(&CaseDraft::new("fall-8", "Kundenauftrag").with_objective("gibt-es-nicht"))
        .unwrap_err();
    assert!(matches!(error, OrganisationError::UnknownElement(_)));
    assert!(service.current("fall-8").unwrap().is_none());
}

#[test]
fn a_retracted_statement_keeps_its_place_in_the_register() {
    let store = store();
    let schemas = schemas();
    let service = cases(&store, &schemas);

    service
        .open(&CaseDraft::new("fall-9", "Kundenauftrag"))
        .unwrap();
    let mut current = service.current("fall-9").unwrap().unwrap();
    current = service
        .add_statement(
            &current,
            CaseStatement::new("a-1", StatementKind::Assumption, "Preis ist fix"),
        )
        .unwrap();
    current = service.retract_statement(&current, "a-1").unwrap();

    assert_eq!(current.statements.len(), 1);
    assert_eq!(current.statements[0].status, StatementStatus::Retracted);
    assert!(service.assess(&current).assumptions.is_empty());

    // Die Historie des Falls bleibt vollständig.
    let history = service.history("fall-9").unwrap();
    assert_eq!(history.len(), 3);
}

#[test]
fn a_dangling_reference_is_reported_as_a_blocker() {
    let store = store();
    let schemas = schemas();
    let service = cases(&store, &schemas);

    service
        .open(&CaseDraft::new("fall-10", "Kundenauftrag"))
        .unwrap();
    let current = service.current("fall-10").unwrap().unwrap();

    // Die Aussage verweist auf eine Aussage, die es nicht gibt.
    let statement = CaseStatement::new("h-1", StatementKind::Hypothesis, "Expres ist noetig")
        .with_derived_from(["r-fehlt"]);
    // Der Fall nimmt die Aussage an, weil die Herleitung formal vorhanden ist.
    let current = service.add_statement(&current, statement).unwrap();

    let assessment = service.assess(&current);
    assert!(matches!(
        assessment.blocking.first(),
        Some(BlockingReason::DanglingReference { .. })
    ));
    assert!(!assessment.ready_for_planning);
}

#[test]
fn a_risk_without_a_covering_requirement_is_reported() {
    let store = store();
    let schemas = schemas();
    let organisation_service = organisation(&store, &schemas);
    let service = cases(&store, &schemas);
    let version = evidence(&store, &schemas, "beleg-4");

    organisation_service
        .publish(
            &ElementDraft::new("risiko-1", ElementKind::Risk, "Lieferverzug")
                .with_risks(["Lieferverzug"]),
        )
        .unwrap();

    service
        .open(&CaseDraft::new("fall-11", "Kundenauftrag").with_risks(["risiko-1"]))
        .unwrap();
    let mut current = service.current("fall-11").unwrap().unwrap();
    current = service
        .add_statement(
            &current,
            CaseStatement::new("r-1", StatementKind::Requirement, "Lieferung bis Freitag")
                .with_evidence([version]),
        )
        .unwrap();

    let assessment = service.assess(&current);
    assert_eq!(assessment.uncovered_risks, vec!["risiko-1".to_owned()]);
    // Ein ungedecktes Risiko blockiert die Planung nicht, wird aber benannt.
    assert!(assessment.ready_for_planning);
}

#[test]
fn a_covering_requirement_clears_the_risk() {
    let store = store();
    let schemas = schemas();
    let organisation_service = organisation(&store, &schemas);
    let service = cases(&store, &schemas);
    let version = evidence(&store, &schemas, "beleg-5");

    organisation_service
        .publish(
            &ElementDraft::new("risiko-2", ElementKind::Risk, "Lieferverzug")
                .with_risks(["Lieferverzug"]),
        )
        .unwrap();

    service
        .open(&CaseDraft::new("fall-12", "Kundenauftrag").with_risks(["risiko-2"]))
        .unwrap();
    let mut current = service.current("fall-12").unwrap().unwrap();
    current = service
        .add_statement(
            &current,
            CaseStatement::new("r-1", StatementKind::Requirement, "Puffer von zwei Tagen")
                .with_evidence([version])
                .with_covers(["risiko-2"]),
        )
        .unwrap();

    let assessment = service.assess(&current);
    assert!(assessment.uncovered_risks.is_empty());
}

#[test]
fn a_statement_may_only_cover_existing_risks() {
    let store = store();
    let schemas = schemas();
    let service = cases(&store, &schemas);
    let version = evidence(&store, &schemas, "beleg-7");

    service
        .open(&CaseDraft::new("fall-14", "Kundenauftrag"))
        .unwrap();
    let current = service.current("fall-14").unwrap().unwrap();

    let error = service
        .add_statement(
            &current,
            CaseStatement::new("r-1", StatementKind::Requirement, "Puffer von zwei Tagen")
                .with_evidence([version])
                .with_covers(["gibt-es-nicht"]),
        )
        .unwrap_err();
    assert!(matches!(error, OrganisationError::UnknownElement(_)));
    assert!(
        service
            .current("fall-14")
            .unwrap()
            .unwrap()
            .statements
            .is_empty()
    );
}

#[test]
fn the_case_keeps_the_protection_level_of_its_evidence() {
    let store = store();
    let schemas = schemas();
    let service = cases(&store, &schemas);
    let version = evidence(&store, &schemas, "beleg-6");

    service
        .open(&CaseDraft::new("fall-13", "Kundenauftrag"))
        .unwrap();
    let current = service.current("fall-13").unwrap().unwrap();
    let current = service
        .add_statement(
            &current,
            CaseStatement::new("r-1", StatementKind::Requirement, "Lieferung bis Freitag")
                .with_evidence([version]),
        )
        .unwrap();

    assert_eq!(current.classification, Classification::Internal);
}

#[test]
fn an_event_becomes_an_evidenced_requirement_of_a_case() {
    let store = store();
    let schemas = schemas();
    let service = cases(&store, &schemas);
    let version = evidence(&store, &schemas, "beleg-7");

    let current = service
        .intake(
            "fall-15",
            "Kundenauftrag",
            "req-1",
            "Der Kunde meldet einen Fehler im Abruf.",
            version.clone(),
        )
        .unwrap();

    assert_eq!(current.state, CaseState::Ready);
    assert_eq!(current.statements.len(), 1);
    assert_eq!(current.statements[0].kind, StatementKind::Requirement);
    assert_eq!(current.statements[0].evidence, vec![version]);
    assert!(service.assess(&current).ready_for_planning);
}

#[test]
fn an_intake_does_not_duplicate_the_case_or_its_statement() {
    let store = store();
    let schemas = schemas();
    let version = evidence(&store, &schemas, "beleg-8");

    let first = cases(&store, &schemas)
        .intake(
            "fall-16",
            "Kundenauftrag",
            "req-1",
            "Fehler",
            version.clone(),
        )
        .unwrap();
    let versions = cases(&store, &schemas).history("fall-16").unwrap().len();
    // Ein Neustart nimmt denselben Fall wieder auf.
    let second = cases(&store, &schemas)
        .intake("fall-16", "Kundenauftrag", "req-1", "Fehler", version)
        .unwrap();

    assert_eq!(first.version_id, second.version_id);
    assert_eq!(second.statements.len(), 1);
    assert_eq!(
        cases(&store, &schemas).history("fall-16").unwrap().len(),
        versions
    );
}

#[test]
fn an_event_without_evidence_does_not_confirm_a_requirement() {
    let store = store();
    let schemas = schemas();
    let service = cases(&store, &schemas);

    let error = service
        .intake(
            "fall-17",
            "Kundenauftrag",
            "req-1",
            "Fehler",
            VersionId("unbekannt:v1".into()),
        )
        .unwrap_err();
    assert!(matches!(error, OrganisationError::UnknownArtifact(_)));
    assert!(service.current("fall-17").unwrap().is_none());
}
