#[path = "coverage_tests.rs"]
mod coverage_tests;
#[path = "purpose_tests.rs"]
mod purpose_tests;

use super::*;
use crate::core::security::SecurityProfile;
use crate::core::{ArtifactId, SourceClass, SourceKind, Trust, TrustLevel};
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

#[path = "evidence_tests.rs"]
mod evidence_tests;
use evidence_tests::seed_verification;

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
    let mut sample =
        crate::runtime::resources::ResourceSample::new(ResourceScope::runtime_task("host-a", 1));
    sample.model_calls = 2;
    ResourceMeter::new(&store, &schemas, &Time)
        .record(&sample)
        .unwrap();

    // Der Stand wird für einen der beiden Zwecke freigegeben, aber nur die
    // Verweise, die zu diesem Zweck gehören.
    let mut request = query(authority("operator", vec![], Classification::Internal));
    request.purpose = "billing".into();
    let released = release(&schemas, &store, &request).unwrap();
    assert_eq!(released.entries.len(), 1);
    // Die Zählung umfasst beide Zwecke und lässt sich nicht aufteilen.
    assert!(released.estimates.is_empty());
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

#[test]
fn a_narrower_release_extends_the_protected_receipt_after_reopening_the_store() {
    let path = receipt_test_path("narrow");
    let schemas = schemas();
    let mut request = query(authority("operator", vec![], Classification::Restricted));
    let store = SqliteArtifactStore::open(&path).unwrap();
    let version = seed(
        &store,
        &schemas,
        "restricted-input",
        Classification::Restricted,
    );
    let mut work = draft("operator", 1);
    work.artifact_versions = vec![version];
    context(&store, &schemas, work, &[]);
    let broad = release(&schemas, &store, &request).unwrap();
    assert_eq!(broad.entries.len(), 1);
    drop(store);

    let store = SqliteArtifactStore::open(&path).unwrap();
    request.authority.max_classification = Classification::Internal;
    let narrow = release(&schemas, &store, &request).unwrap();
    assert!(narrow.entries.is_empty());
    let receipt = store.get(&narrow.receipt_version_id).unwrap().unwrap();
    let previous = store.get(&broad.receipt_version_id).unwrap().unwrap();
    assert_eq!(receipt.artifact_id, previous.artifact_id);
    assert_eq!(receipt.version, previous.version + 1);
    assert_eq!(receipt.security.effective(), Classification::Restricted);
    assert!(receipt.provenance.unwrap().parents.is_empty());
    drop(store);
    std::fs::remove_file(path).unwrap();
}

fn receipt_test_path(label: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!(
        "arcs-release-{label}-{}-{}.sqlite",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ))
}

#[test]
fn simultaneous_queries_create_distinct_receipt_versions() {
    let path = receipt_test_path("concurrent");
    let schemas = schemas();
    let store = SqliteArtifactStore::open(&path).unwrap();
    context(&store, &schemas, draft("operator", 1), &[]);
    let barrier = std::sync::Barrier::new(4);
    let ids = std::thread::scope(|scope| {
        let mut workers = Vec::new();
        for _ in 0..4 {
            workers.push(scope.spawn(|| {
                let reader = SqliteArtifactStore::open(&path).unwrap();
                let query = query(authority("operator", vec![], Classification::Internal));
                barrier.wait();
                release(&schemas, &reader, &query)
                    .unwrap()
                    .receipt_version_id
            }));
        }
        workers
            .into_iter()
            .map(|worker| worker.join().unwrap())
            .collect::<Vec<_>>()
    });
    let mut versions: Vec<_> = ids
        .iter()
        .map(|id| store.get(id).unwrap().unwrap().version)
        .collect();
    versions.sort_unstable();
    assert_eq!(versions, [1, 2, 3, 4]);
    drop(store);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn task_estimates_remain_isolated_when_runtimes_reuse_a_sequence_after_restart() {
    use crate::runtime::resources::{ResourceMeter, ResourceSample, ResourceScope};
    let path = std::env::temp_dir().join(format!(
        "arcs-status-meter-{}-{:?}.sqlite",
        std::process::id(),
        std::thread::current().id()
    ));
    let schemas = schemas();
    let allowed_id;
    {
        let store = SqliteArtifactStore::open(&path).unwrap();
        allowed_id = context(&store, &schemas, draft("operator", 1), &[]).context_id;
        let mut private = draft("private", 1);
        private.runtime_id = "host-b".into();
        context(&store, &schemas, private, &[]);

        let meter = ResourceMeter::new(&store, &schemas, &Time);
        for (scope, calls) in [
            (ResourceScope::task("1"), 50),
            (ResourceScope::runtime_task("host-b", 1), 9),
        ] {
            let mut sample = ResourceSample::new(scope);
            sample.model_calls = calls;
            meter.record(&sample).unwrap();
        }
        let request = query(authority("operator", vec![], Classification::Internal));
        let report = release(&schemas, &store, &request).unwrap();
        assert_eq!(report.entries.len(), 1);
        assert!(report.estimates.is_empty());
        let mut sample = ResourceSample::new(ResourceScope::runtime_task("host-a", 1));
        sample.model_calls = 2;
        meter.record(&sample).unwrap();
    }
    {
        let store = SqliteArtifactStore::open(&path).unwrap();
        let request = query(authority("operator", vec![], Classification::Internal));
        let report = release(&schemas, &store, &request).unwrap();
        assert_eq!(report.estimates.len(), 1);
        assert_eq!(report.estimates[0].scope, format!("task:{allowed_id}"));
        assert_eq!(report.estimates[0].model_calls, 2);
        let meter = ResourceMeter::new(&store, &schemas, &Time);
        let usage = meter
            .usage(&ResourceScope::runtime_task("host-a", 1))
            .unwrap()
            .unwrap();
        let receipt = store.get(&report.receipt_version_id).unwrap().unwrap();
        assert_eq!(
            receipt.provenance.unwrap().parents,
            vec![
                report.entries[0].context_version.clone(),
                usage.version_id.0
            ]
        );
        assert_eq!(
            meter
                .usage(&ResourceScope::task("1"))
                .unwrap()
                .unwrap()
                .model_calls,
            50
        );
    }
    std::fs::remove_file(path).unwrap();
}

#[test]
fn a_status_estimate_respects_the_measurements_own_classification_and_purpose() {
    use crate::runtime::resources::{ResourceMeter, ResourceSample, ResourceScope};
    let schemas = schemas();
    let store = store();
    context(&store, &schemas, draft("operator", 1), &[]);
    let scope = ResourceScope::runtime_task("host-a", 1);
    let meter = ResourceMeter::new(&store, &schemas, &Time);
    let mut sample = ResourceSample::new(scope.clone());
    sample.model_calls = 3;
    meter.record(&sample).unwrap();

    let usage = meter.usage(&scope).unwrap().unwrap();
    let mut updated = store.get(&usage.version_id).unwrap().unwrap();
    updated.version += 1;
    updated.version_id = VersionId(format!("{}:v{}", updated.artifact_id.0, updated.version));
    updated.security = SecurityProfile {
        purpose: Some("billing".into()),
        ..SecurityProfile::declared(Classification::Confidential)
    };
    store.append_current_resolved(&updated, &schemas).unwrap();

    let mut request = query(authority("operator", vec![], Classification::Confidential));
    assert!(
        release(&schemas, &store, &request)
            .unwrap()
            .estimates
            .is_empty()
    );
    request.purpose = "billing".into();
    let allowed = release(&schemas, &store, &request).unwrap();
    assert_eq!(allowed.estimates[0].model_calls, 3);
    let receipt = store.get(&allowed.receipt_version_id).unwrap().unwrap();
    assert_eq!(receipt.security.effective(), Classification::Confidential);
    assert!(
        receipt
            .provenance
            .unwrap()
            .parents
            .contains(&updated.version_id.0)
    );
    request.authority.max_classification = Classification::Internal;
    let denied = release(&schemas, &store, &request).unwrap();
    assert!(denied.estimates.is_empty());
    let receipt = store.get(&denied.receipt_version_id).unwrap().unwrap();
    assert!(
        !receipt
            .provenance
            .unwrap()
            .parents
            .contains(&updated.version_id.0)
    );
}
