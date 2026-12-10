use super::*;
use crate::runtime::work_context::{WaitCondition, WaitKind};

fn bound_result(id: &str, version: VersionId) -> ContextChange {
    ContextChange::Operation {
        operation: ContextOperation {
            operation_id: id.into(),
            kind: "reasoning".into(),
            state: OperationState::Succeeded,
            version_id: Some(version),
        },
    }
}

fn running() -> ContextChange {
    ContextChange::State {
        state: WorkContextState::Running,
        waiting_for: Vec::new(),
        reason: "started".into(),
    }
}

#[test]
fn mixed_purposes_filter_operation_and_wait_metadata_with_their_results() {
    let store = store();
    let schemas = schemas();
    let billing = seed_purpose(
        &store,
        &schemas,
        "invoice",
        Classification::Internal,
        "billing",
    );
    let payroll = seed_purpose(
        &store,
        &schemas,
        "payroll-data",
        Classification::Internal,
        "payroll",
    );
    let mut work = draft("operator", 1);
    work.artifact_versions = vec![billing.clone()];
    context(
        &store,
        &schemas,
        work,
        &[
            running(),
            bound_result("payroll-operation", payroll.clone()),
            ContextChange::State {
                state: WorkContextState::Waiting,
                waiting_for: vec![WaitCondition {
                    kind: WaitKind::Approval,
                    reference: "payroll-operation".into(),
                }],
                reason: "awaiting approval".into(),
            },
        ],
    );

    let mut request = query(authority("operator", vec![], Classification::Internal));
    request.purpose = "billing".into();
    let release_for_billing = release(&schemas, &store, &request).unwrap();
    let entry = &release_for_billing.entries[0];
    assert_eq!(entry.artifact_versions, vec![billing.0]);
    assert!(entry.operations.is_empty());
    assert_eq!(entry.status, ReleaseStatus::Waiting);
    assert!(entry.detail.is_none());
    let receipt = store
        .get(&release_for_billing.receipt_version_id)
        .unwrap()
        .unwrap();
    assert_eq!(receipt.security.purpose.as_deref(), Some("billing"));
    assert!(!receipt.payload.to_string().contains("payroll"));

    request.purpose = "payroll".into();
    let release_for_payroll = release(&schemas, &store, &request).unwrap();
    let entry = &release_for_payroll.entries[0];
    assert!(entry.artifact_versions.is_empty());
    assert_eq!(entry.operations.len(), 1);
    assert_eq!(
        entry.operations[0].version_id.as_deref(),
        Some(payroll.0.as_str())
    );

    request.purpose = "personal".into();
    let unrelated = release(&schemas, &store, &request).unwrap();
    assert!(unrelated.entries.is_empty());
    let receipt = store.get(&unrelated.receipt_version_id).unwrap().unwrap();
    assert!(receipt.provenance.unwrap().parents.is_empty());
}

#[test]
fn a_result_binds_the_purpose_even_without_a_separate_input_reference() {
    let store = store();
    let schemas = schemas();
    let version = seed_purpose(
        &store,
        &schemas,
        "invoice",
        Classification::Internal,
        "billing",
    );
    context(
        &store,
        &schemas,
        draft("operator", 1),
        &[running(), bound_result("issue-invoice", version.clone())],
    );

    let mut request = query(authority("operator", vec![], Classification::Internal));
    let unrelated = release(&schemas, &store, &request).unwrap();
    assert!(unrelated.entries.is_empty());

    request.purpose = "billing".into();
    let admitted = release(&schemas, &store, &request).unwrap();
    assert_eq!(
        admitted.entries[0].operations[0].version_id.as_deref(),
        Some(version.0.as_str())
    );
}

#[test]
fn an_explicit_context_purpose_cannot_be_widened_by_a_matching_source() {
    let store = store();
    let schemas = schemas();
    let input = seed_purpose(
        &store,
        &schemas,
        "input",
        Classification::Internal,
        "forecast",
    );
    let mut work = draft("operator", 1);
    work.artifact_versions = vec![input];
    let current = context(&store, &schemas, work, &[]);
    let mut artifact = store.get(&current.version_id).unwrap().unwrap();
    artifact.version += 1;
    artifact.version_id = VersionId(format!("{}:v{}", artifact.artifact_id.0, artifact.version));
    artifact.security.purpose = Some("billing".into());
    store.append_current_resolved(&artifact, &schemas).unwrap();

    let mut request = query(authority("operator", vec![], Classification::Internal));
    request.purpose = "forecast".into();
    let released = release(&schemas, &store, &request).unwrap();
    assert!(released.entries.is_empty());
}

#[test]
fn a_reopened_store_applies_result_classification_and_omits_unresolved_results() {
    let path = std::env::temp_dir().join(format!(
        "arcs-status-result-class-{}-{}.sqlite",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let schemas = schemas();
    let protected = {
        let store = SqliteArtifactStore::open(&path).unwrap();
        let protected = seed(
            &store,
            &schemas,
            "protected-result",
            Classification::Restricted,
        );
        context(
            &store,
            &schemas,
            draft("operator", 1),
            &[
                running(),
                bound_result("restricted-operation", protected.clone()),
                bound_result("unresolved-operation", VersionId("unknown-result".into())),
            ],
        );
        protected
    };
    {
        let store = SqliteArtifactStore::open(&path).unwrap();
        let mut request = query(authority("operator", vec![], Classification::Internal));
        let limited = release(&schemas, &store, &request).unwrap();
        assert_eq!(limited.entries.len(), 1);
        assert!(limited.entries[0].operations.is_empty());
        assert_eq!(limited.entries[0].classification, Classification::Internal);

        request.authority.max_classification = Classification::Restricted;
        let cleared = release(&schemas, &store, &request).unwrap();
        let entry = &cleared.entries[0];
        assert_eq!(entry.operations.len(), 1);
        assert_eq!(
            entry.operations[0].version_id.as_deref(),
            Some(protected.0.as_str())
        );
        assert_eq!(entry.classification, Classification::Restricted);
        let receipt = store.get(&cleared.receipt_version_id).unwrap().unwrap();
        assert_eq!(receipt.security.effective(), Classification::Restricted);
    }
    std::fs::remove_file(path).unwrap();
}
