use super::*;
use crate::core::security::SecurityProfile;
use crate::core::{ArtifactId, SourceClass, SourceKind, Trust, TrustLevel, validate_artifact};
use crate::runtime::work_context::{
    ContextChange, MemoryView, OperationState, WorkBudget, WorkContextDraft,
};
use serde_json::json;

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

/// Legt ein Eingabeartefakt mit der gewünschten Schutzstufe an.
fn seed(
    store: &SqliteArtifactStore,
    schemas: &SchemaRegistry,
    id: &str,
    classification: Classification,
) -> VersionId {
    let artifact = Artifact {
        security: SecurityProfile::declared(classification),
        ..Artifact::new(
            id,
            format!("{id}-v1"),
            "input",
            "arcs.input.v1",
            "2026-11-28T09:00:00Z",
            Actor {
                actor_type: ActorType::Human,
                id: "user".into(),
            },
            Source {
                kind: SourceKind::Chat,
                reference: "test".into(),
            },
            Trust {
                level: TrustLevel::High,
                source_class: SourceClass::Human,
            },
            "test",
            json!({"raw_text":"vertraulicher Inhalt"}),
        )
    };
    store.append(&artifact, schemas).unwrap();
    artifact.version_id
}

/// Legt ein Eingabeartefakt an, das nur für einen Zweck verarbeitet werden darf.
fn seed_purpose(
    store: &SqliteArtifactStore,
    schemas: &SchemaRegistry,
    id: &str,
    classification: Classification,
    purpose: &str,
) -> VersionId {
    let artifact = Artifact {
        security: SecurityProfile {
            purpose: Some(purpose.to_owned()),
            ..SecurityProfile::declared(classification)
        },
        ..Artifact::new(
            id,
            format!("{id}-v1"),
            "input",
            "arcs.input.v1",
            "2026-11-28T09:00:00Z",
            Actor {
                actor_type: ActorType::Human,
                id: "user".into(),
            },
            Source {
                kind: SourceKind::Chat,
                reference: "test".into(),
            },
            Trust {
                level: TrustLevel::High,
                source_class: SourceClass::Human,
            },
            "test",
            json!({"raw_text":"zweckgebundener Inhalt"}),
        )
    };
    store.append(&artifact, schemas).unwrap();
    artifact.version_id
}

/// Legt einen Prüfbericht zu einem Ergebnis an.
fn seed_verification(store: &SqliteArtifactStore, schemas: &SchemaRegistry, target: &VersionId) {
    let artifact = Artifact {
        security: SecurityProfile::declared(Classification::Internal),
        ..Artifact::new(
            format!("verification-{}", target.0),
            format!("verification-{}-v1", target.0),
            "verification_report",
            "arcs.verification_report.v1",
            "2026-11-28T09:00:00Z",
            Actor {
                actor_type: ActorType::System,
                id: "arcs.verification".into(),
            },
            Source {
                kind: SourceKind::Internal,
                reference: format!("verification:{}", target.0),
            },
            Trust {
                level: TrustLevel::High,
                source_class: SourceClass::System,
            },
            format!("verification:{}", target.0),
            json!({
                "target_version": target.0,
                "verdict": "pass",
                "findings": [{"check":"contract","verdict":"pass","detail":"ok"}]
            }),
        )
    };
    validate_artifact(&artifact, schemas).unwrap();
    store.append(&artifact, schemas).unwrap();
}

fn draft(role_id: &str, sequence: u64) -> WorkContextDraft {
    WorkContextDraft {
        runtime_id: "host-a".into(),
        task_sequence: sequence,
        route_id: "route-a".into(),
        goal_id: Some("goal-1".into()),
        plan_revision: None,
        authority: AuthorityScope {
            role_id: role_id.into(),
            capabilities: vec!["reason.propose".into()],
            permissions: vec![],
        },
        memory: MemoryView {
            schema_ids: vec!["arcs.input.v1".into()],
            max_classification: Classification::Internal,
        },
        priority: 1,
        budget: WorkBudget {
            max_model_calls: 4,
            max_tokens: 8_000,
            max_cost_micros: 5_000,
            max_wall_clock_ms: 60_000,
        },
        artifact_versions: Vec::new(),
    }
}

/// Legt einen Arbeitskontext an und bringt ihn in einen Zustand.
fn context(
    store: &SqliteArtifactStore,
    schemas: &SchemaRegistry,
    draft: WorkContextDraft,
    changes: &[ContextChange],
) -> WorkContext {
    let service = WorkContextService::new(store, schemas, &Time);
    let current = service.open(&draft).unwrap();
    if changes.is_empty() {
        current
    } else {
        service.advance(&current, changes).unwrap()
    }
}

fn authority(role_id: &str, permissions: Vec<&str>, ceiling: Classification) -> ReleaseAuthority {
    ReleaseAuthority {
        requester: "operator-1".into(),
        scope: AuthorityScope {
            role_id: role_id.into(),
            capabilities: vec!["reason.propose".into()],
            permissions: permissions.into_iter().map(str::to_owned).collect(),
        },
        max_classification: ceiling,
    }
}

fn query(authority: ReleaseAuthority) -> ReleaseQuery {
    ReleaseQuery {
        authority,
        purpose: "status".into(),
        runtime_id: None,
        limit: 64,
    }
}

fn release<'a>(
    schemas: &'a SchemaRegistry,
    store: &'a SqliteArtifactStore,
    query: &ReleaseQuery,
) -> Result<InformationRelease, ReleaseError> {
    ReleaseService::new(schemas, store, &Time).release(query)
}

#[test]
fn an_authorised_query_releases_the_own_running_work() {
    let schemas = schemas();
    let store = store();
    context(&store, &schemas, draft("operator", 1), &[]);
    context(&store, &schemas, draft("operator", 2), &[]);

    let released = release(
        &schemas,
        &store,
        &query(authority("operator", vec![], Classification::Internal)),
    )
    .unwrap();

    assert_eq!(released.entries.len(), 2);
    assert_eq!(released.count(ReleaseStatus::Running), 2);
    assert_eq!(released.count(ReleaseStatus::Evidenced), 0);
    assert_eq!(released.requester, "operator-1");
}

#[test]
fn a_foreign_role_receives_nothing() {
    let schemas = schemas();
    let store = store();
    context(&store, &schemas, draft("operator", 1), &[]);

    let released = release(
        &schemas,
        &store,
        &query(authority("assistant", vec![], Classification::Internal)),
    )
    .unwrap();

    assert!(released.entries.is_empty());
    // Die Ablehnung ist ein Vorgang: Der Beleg existiert und nennt die
    // Anfrage, auch wenn er nichts freigibt.
    let receipt = store.get(&released.receipt_version_id).unwrap().unwrap();
    assert_eq!(receipt.payload["requester"], "operator-1");
    assert_eq!(receipt.payload["entries"].as_array().unwrap().len(), 0);
}

#[test]
fn an_explicit_permission_reaches_across_roles() {
    let schemas = schemas();
    let store = store();
    context(&store, &schemas, draft("operator", 1), &[]);

    let released = release(
        &schemas,
        &store,
        &query(authority(
            "assistant",
            vec![crate::runtime::work_context::PERMISSION_READ_ALL],
            Classification::Internal,
        )),
    )
    .unwrap();

    assert_eq!(released.entries.len(), 1);
    assert_eq!(released.entries[0].route_id, "route-a");
}

#[test]
fn a_higher_classification_is_not_released() {
    let schemas = schemas();
    let store = store();
    let confidential = seed(
        &store,
        &schemas,
        "input-secret",
        Classification::Confidential,
    );
    let mut draft = draft("operator", 1);
    draft.artifact_versions = vec![confidential];
    context(&store, &schemas, draft, &[]);

    let released = release(
        &schemas,
        &store,
        &query(authority("operator", vec![], Classification::Internal)),
    )
    .unwrap();
    assert!(released.entries.is_empty());

    // Mit ausreichender Stufe wird derselbe Stand freigegeben.
    let released = release(
        &schemas,
        &store,
        &query(authority("operator", vec![], Classification::Confidential)),
    )
    .unwrap();
    assert_eq!(released.entries.len(), 1);
    assert_eq!(
        released.entries[0].classification,
        Classification::Confidential
    );
}

#[test]
fn a_completed_result_without_evidence_stays_an_open_decision() {
    let schemas = schemas();
    let store = store();
    let result = seed(&store, &schemas, "input-result", Classification::Internal);
    let mut draft = draft("operator", 1);
    draft.artifact_versions = vec![result.clone()];
    let current = context(
        &store,
        &schemas,
        draft,
        &[ContextChange::State {
            state: WorkContextState::Running,
            waiting_for: Vec::new(),
            reason: "started".into(),
        }],
    );
    let service = WorkContextService::new(&store, &schemas, &Time);
    service
        .advance(
            &current,
            &[
                ContextChange::Operation {
                    operation: ContextOperation {
                        operation_id: "reasoning:1".into(),
                        kind: "reasoning".into(),
                        state: OperationState::Succeeded,
                        version_id: Some(result.clone()),
                    },
                },
                ContextChange::State {
                    state: WorkContextState::Completed,
                    waiting_for: Vec::new(),
                    reason: "done".into(),
                },
            ],
        )
        .unwrap();

    let released = release(
        &schemas,
        &store,
        &query(authority("operator", vec![], Classification::Internal)),
    )
    .unwrap();
    assert_eq!(released.count(ReleaseStatus::OpenDecision), 1);
    assert_eq!(released.count(ReleaseStatus::Evidenced), 0);

    // Mit einem Prüfbericht wird derselbe Stand zum belegten Ergebnis.
    seed_verification(&store, &schemas, &result);
    let released = release(
        &schemas,
        &store,
        &query(authority("operator", vec![], Classification::Internal)),
    )
    .unwrap();
    assert_eq!(released.count(ReleaseStatus::Evidenced), 1);
    assert_eq!(released.count(ReleaseStatus::OpenDecision), 0);
}

#[test]
fn a_waiting_activity_names_its_reason() {
    let schemas = schemas();
    let store = store();
    let running = context(
        &store,
        &schemas,
        draft("operator", 1),
        &[ContextChange::State {
            state: WorkContextState::Running,
            waiting_for: Vec::new(),
            reason: "started".into(),
        }],
    );
    let service = WorkContextService::new(&store, &schemas, &Time);
    service
        .advance(
            &running,
            &[ContextChange::State {
                state: WorkContextState::Waiting,
                waiting_for: vec![crate::runtime::work_context::WaitCondition {
                    kind: crate::runtime::work_context::WaitKind::Approval,
                    reference: "approval:1".into(),
                }],
                reason: "waiting for a decision".into(),
            }],
        )
        .unwrap();

    let released = release(
        &schemas,
        &store,
        &query(authority("operator", vec![], Classification::Internal)),
    )
    .unwrap();

    assert_eq!(released.count(ReleaseStatus::Waiting), 1);
    let entry = &released.entries[0];
    assert_eq!(entry.detail.as_deref(), Some("approval: approval:1"));
}

#[test]
fn the_receipt_names_no_payload() {
    let schemas = schemas();
    let store = store();
    let input = seed(&store, &schemas, "input-private", Classification::Internal);
    let mut draft = draft("operator", 1);
    draft.artifact_versions = vec![input];
    context(&store, &schemas, draft, &[]);

    let released = release(
        &schemas,
        &store,
        &query(authority("operator", vec![], Classification::Internal)),
    )
    .unwrap();
    let receipt = store.get(&released.receipt_version_id).unwrap().unwrap();
    let encoded = serde_json::to_string(&receipt.payload).unwrap();
    assert!(
        !encoded.contains("vertraulicher Inhalt"),
        "the receipt must not carry payload content: {encoded}"
    );
}

#[test]
fn repeated_queries_extend_one_receipt() {
    let schemas = schemas();
    let store = store();
    context(&store, &schemas, draft("operator", 1), &[]);

    let first = release(
        &schemas,
        &store,
        &query(authority("operator", vec![], Classification::Internal)),
    )
    .unwrap();
    let second = release(
        &schemas,
        &store,
        &query(authority("operator", vec![], Classification::Internal)),
    )
    .unwrap();

    assert_ne!(first.receipt_version_id, second.receipt_version_id);
    let first_receipt = store.get(&first.receipt_version_id).unwrap().unwrap();
    let second_receipt = store.get(&second.receipt_version_id).unwrap().unwrap();
    assert_eq!(first_receipt.artifact_id, second_receipt.artifact_id);
    assert_eq!(second_receipt.version, first_receipt.version + 1);
}

#[test]
fn a_changed_state_shows_up_in_the_next_release() {
    let schemas = schemas();
    let store = store();
    let current = context(
        &store,
        &schemas,
        draft("operator", 1),
        &[ContextChange::State {
            state: WorkContextState::Running,
            waiting_for: Vec::new(),
            reason: "started".into(),
        }],
    );
    let service = WorkContextService::new(&store, &schemas, &Time);
    service
        .advance(
            &current,
            &[ContextChange::State {
                state: WorkContextState::Completed,
                waiting_for: Vec::new(),
                reason: "done".into(),
            }],
        )
        .unwrap();

    let released = release(
        &schemas,
        &store,
        &query(authority("operator", vec![], Classification::Internal)),
    )
    .unwrap();
    assert_eq!(released.entries[0].state, "completed");
    assert_eq!(released.count(ReleaseStatus::OpenDecision), 1);
}

#[test]
fn a_limit_bounds_the_release() {
    let schemas = schemas();
    let store = store();
    for sequence in 1..=3 {
        context(&store, &schemas, draft("operator", sequence), &[]);
    }
    let mut request = query(authority("operator", vec![], Classification::Internal));
    request.limit = 2;

    let released = release(&schemas, &store, &request).unwrap();
    assert_eq!(released.entries.len(), 2);
}

#[test]
fn an_invalid_request_is_refused() {
    let schemas = schemas();
    let store = store();

    let mut request = query(authority("operator", vec![], Classification::Internal));
    request.limit = 0;
    assert!(matches!(
        release(&schemas, &store, &request),
        Err(ReleaseError::Invalid(_))
    ));

    let mut request = query(authority("operator", vec![], Classification::Internal));
    request.purpose = "   ".into();
    assert!(matches!(
        release(&schemas, &store, &request),
        Err(ReleaseError::Invalid(_))
    ));

    let mut request = query(authority("operator", vec![], Classification::Internal));
    request.authority.requester = String::new();
    assert!(matches!(
        release(&schemas, &store, &request),
        Err(ReleaseError::Invalid(_))
    ));
}

#[test]
fn a_runtime_filter_bounds_the_release() {
    let schemas = schemas();
    let store = store();
    context(&store, &schemas, draft("operator", 1), &[]);
    let mut other = draft("operator", 2);
    other.runtime_id = "host-b".into();
    context(&store, &schemas, other, &[]);

    let mut request = query(authority("operator", vec![], Classification::Internal));
    request.runtime_id = Some("host-a".into());
    let released = release(&schemas, &store, &request).unwrap();

    assert_eq!(released.entries.len(), 1);
    assert_eq!(released.entries[0].task_sequence, 1);
}

#[test]
fn the_receipt_names_the_applied_rules() {
    let schemas = schemas();
    let store = store();
    context(&store, &schemas, draft("operator", 1), &[]);

    let released = release(
        &schemas,
        &store,
        &query(authority("operator", vec![], Classification::Internal)),
    )
    .unwrap();
    let receipt = store.get(&released.receipt_version_id).unwrap().unwrap();
    assert_eq!(receipt.payload["purpose"], "status");
    assert_eq!(receipt.payload["role_id"], "operator");
    assert_eq!(receipt.payload["max_classification"], "internal");
    assert_eq!(receipt.payload["entries"][0]["route_id"], "route-a");
    // Der Beleg erbt die Stufe seiner Herkunft.
    assert_eq!(
        receipt.security.effective(),
        Classification::Internal,
        "the receipt must not weaken below its source"
    );
    assert!(
        receipt
            .provenance
            .as_ref()
            .unwrap()
            .parents
            .iter()
            .any(|parent| parent.starts_with("work-context:"))
    );
    let _ = ArtifactId("unused".into());
}

#[test]
fn a_purpose_bound_activity_is_withheld_for_another_purpose() {
    let schemas = schemas();
    let store = store();
    let bound = seed_purpose(
        &store,
        &schemas,
        "input-billing",
        Classification::Internal,
        "billing",
    );
    let mut draft = draft("operator", 1);
    draft.artifact_versions = vec![bound];
    context(&store, &schemas, draft, &[]);

    // Der Zweck der Anfrage passt nicht zur Tätigkeit: Es wird nichts
    // offengelegt, auch kein Hinweis auf die Existenz der Tätigkeit.
    let released = release(
        &schemas,
        &store,
        &query(authority("operator", vec![], Classification::Internal)),
    )
    .unwrap();
    assert!(released.entries.is_empty());
    let receipt = store.get(&released.receipt_version_id).unwrap().unwrap();
    assert_eq!(receipt.payload["entries"].as_array().unwrap().len(), 0);

    // Derselbe Stand wird für den passenden Zweck freigegeben.
    let mut request = query(authority("operator", vec![], Classification::Internal));
    request.purpose = "billing".into();
    let released = release(&schemas, &store, &request).unwrap();
    assert_eq!(released.entries.len(), 1);
    assert_eq!(released.entries[0].artifact_versions.len(), 1);
}

#[test]
fn a_reference_is_named_only_for_its_own_purpose() {
    let schemas = schemas();
    let store = store();
    let billing = seed_purpose(
        &store,
        &schemas,
        "input-billing",
        Classification::Internal,
        "billing",
    );
    let personnel = seed_purpose(
        &store,
        &schemas,
        "input-personnel",
        Classification::Internal,
        "personnel",
    );
    let mut draft = draft("operator", 1);
    draft.artifact_versions = vec![billing.clone(), personnel.clone()];
    context(&store, &schemas, draft, &[]);

    // Der Stand wird für einen der beiden Zwecke freigegeben, aber nur die
    // Verweise, die zu diesem Zweck gehören.
    let mut request = query(authority("operator", vec![], Classification::Internal));
    request.purpose = "billing".into();
    let released = release(&schemas, &store, &request).unwrap();
    assert_eq!(released.entries.len(), 1);
    assert_eq!(
        released.entries[0].artifact_versions,
        vec![billing.0.clone()]
    );

    // Für einen dritten Zweck wird die Tätigkeit nicht freigegeben.
    let mut request = query(authority("operator", vec![], Classification::Internal));
    request.purpose = "reporting".into();
    let released = release(&schemas, &store, &request).unwrap();
    assert!(released.entries.is_empty());
}

#[test]
fn an_unbound_activity_stays_releasable_for_any_purpose() {
    let schemas = schemas();
    let store = store();
    context(&store, &schemas, draft("operator", 1), &[]);

    // Ohne erklärten Zweck bindet die Tätigkeit keinen Zweck. Die Freigabe
    // bleibt trotzdem an Authority und Schutzstufe gebunden.
    let mut request = query(authority("operator", vec![], Classification::Internal));
    request.purpose = "reporting".into();
    let released = release(&schemas, &store, &request).unwrap();
    assert_eq!(released.entries.len(), 1);
}
