use super::*;
use crate::approval::{ApprovalDecision, ApprovalService};
use crate::core::SequenceIdGenerator;
use crate::store::relation_kinds;
use crate::verification::{
    VerificationError, VerificationResult, VerificationService, VerificationVerdict, Verifier,
};

struct Verdict(VerificationVerdict);

impl Verifier for Verdict {
    fn verify(&self, _: &Artifact) -> Result<VerificationResult, VerificationError> {
        Ok(VerificationResult {
            verdict: self.0,
            findings: vec![],
        })
    }
}

pub(super) fn seed_verification(
    store: &SqliteArtifactStore,
    schemas: &SchemaRegistry,
    target: &VersionId,
) -> Artifact {
    VerificationService::new(
        schemas,
        store,
        &mut SequenceIdGenerator::new("evidence"),
        &Time,
    )
    .verify(target, &Verdict(VerificationVerdict::Pass))
    .unwrap()
}

fn completed(store: &SqliteArtifactStore, schemas: &SchemaRegistry) -> VersionId {
    let target = seed(store, schemas, "result", Classification::Internal);
    context(
        store,
        schemas,
        draft("operator", 1),
        &[
            ContextChange::State {
                state: WorkContextState::Running,
                waiting_for: vec![],
                reason: "start".into(),
            },
            ContextChange::Operation {
                operation: ContextOperation {
                    operation_id: "reasoning:1".into(),
                    kind: "reasoning".into(),
                    state: OperationState::Succeeded,
                    version_id: Some(target.clone()),
                },
            },
            ContextChange::State {
                state: WorkContextState::Completed,
                waiting_for: vec![],
                reason: "done".into(),
            },
        ],
    );
    target
}

fn status_request() -> ReleaseQuery {
    query(authority("operator", vec![], Classification::Internal))
}

#[test]
fn latest_verdict_and_decision_govern_status_after_reopening() {
    let path = std::env::temp_dir().join(format!(
        "arcs-release-evidence-{}-{}.sqlite",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let schemas = schemas();
    let mut ids = SequenceIdGenerator::new("decision");
    let store = SqliteArtifactStore::open(&path).unwrap();
    let target = completed(&store, &schemas);
    let request = status_request();
    let report = seed_verification(&store, &schemas, &target);

    for decision in [ApprovalDecision::Approved, ApprovalDecision::Rejected] {
        let approval = ApprovalService::new(&schemas, &store, &mut ids, &Time)
            .decide(
                &target,
                &report.version_id,
                decision,
                Actor {
                    actor_type: ActorType::Human,
                    id: "operator".into(),
                },
                "review".into(),
            )
            .unwrap();
        let released = release(&schemas, &store, &request).unwrap();
        if decision == ApprovalDecision::Approved {
            assert_eq!(released.entries[0].status, ReleaseStatus::Evidenced);
            let receipt = store.get(&released.receipt_version_id).unwrap().unwrap();
            let parents = receipt.provenance.unwrap().parents;
            assert!(parents.contains(&approval.version_id.0));
            assert!(parents.contains(&report.version_id.0));
        } else {
            assert_eq!(released.entries[0].status, ReleaseStatus::OpenDecision);
        }
    }
    drop(store);
    let store = SqliteArtifactStore::open(&path).unwrap();
    assert_eq!(
        release(&schemas, &store, &request).unwrap().entries[0].status,
        ReleaseStatus::OpenDecision
    );

    for verdict in [
        VerificationVerdict::Fail,
        VerificationVerdict::Unknown,
        VerificationVerdict::Pass,
    ] {
        let report = VerificationService::new(&schemas, &store, &mut ids, &Time)
            .verify(&target, &Verdict(verdict))
            .unwrap();
        assert_eq!(
            release(&schemas, &store, &request).unwrap().entries[0].status,
            ReleaseStatus::OpenDecision
        );
        if verdict == VerificationVerdict::Pass {
            ApprovalService::new(&schemas, &store, &mut ids, &Time)
                .decide(
                    &target,
                    &report.version_id,
                    ApprovalDecision::Approved,
                    Actor {
                        actor_type: ActorType::Human,
                        id: "operator".into(),
                    },
                    "review".into(),
                )
                .unwrap();
            assert_eq!(
                release(&schemas, &store, &request).unwrap().entries[0].status,
                ReleaseStatus::Evidenced
            );
        }
    }
    drop(store);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn only_positive_linked_verification_from_the_core_counts() {
    let schemas = schemas();
    let store = store();
    let target = completed(&store, &schemas);
    let request = status_request();
    let mut ids = SequenceIdGenerator::new("checks");
    for verdict in [
        VerificationVerdict::Unknown,
        VerificationVerdict::Pass,
        VerificationVerdict::Fail,
    ] {
        VerificationService::new(&schemas, &store, &mut ids, &Time)
            .verify(&target, &Verdict(verdict))
            .unwrap();
        assert_eq!(
            release(&schemas, &store, &request).unwrap().entries[0].status,
            if verdict == VerificationVerdict::Pass {
                ReleaseStatus::Evidenced
            } else {
                ReleaseStatus::OpenDecision
            }
        );
    }

    let report = seed_verification(&store, &schemas, &target);
    // A verification-shaped record without the typed link, or from another producer, is insufficient.
    for (name, producer, linked) in [
        ("unlinked", "arcs.verification", false),
        ("foreign", "external.source", true),
    ] {
        let mut record = report.clone();
        record.artifact_id = ArtifactId(name.into());
        record.version_id = VersionId(format!("{name}:v1"));
        record.created_by.id = producer.into();
        let relation = (target.clone(), relation_kinds::verifies());
        let relations = if linked {
            std::slice::from_ref(&relation)
        } else {
            &[]
        };
        store.append_related(&record, &schemas, relations).unwrap();
        assert_eq!(
            release(&schemas, &store, &request).unwrap().entries[0].status,
            ReleaseStatus::OpenDecision
        );
    }
}

#[test]
fn the_receipt_inherits_the_classification_of_visible_evidence() {
    let schemas = schemas();
    let store = store();
    let target = completed(&store, &schemas);
    let mut report = seed_verification(&store, &schemas, &target);
    report.artifact_id = ArtifactId("restricted-report".into());
    report.version_id = VersionId("restricted-report:v1".into());
    report.security = SecurityProfile {
        purpose: Some("review".into()),
        ..SecurityProfile::declared(Classification::Confidential)
    };
    store
        .append_related(&report, &schemas, &[(target, relation_kinds::verifies())])
        .unwrap();

    let mut request = status_request();
    request.purpose = "review".into();
    assert_eq!(
        release(&schemas, &store, &request).unwrap().entries[0].status,
        ReleaseStatus::OpenDecision
    );
    request.authority.max_classification = Classification::Confidential;
    request.purpose = "status".into();
    assert_eq!(
        release(&schemas, &store, &request).unwrap().entries[0].status,
        ReleaseStatus::OpenDecision
    );
    request.purpose = "review".into();
    let released = release(&schemas, &store, &request).unwrap();
    assert_eq!(released.entries[0].status, ReleaseStatus::Evidenced);
    assert_eq!(
        released.entries[0].classification,
        Classification::Confidential
    );
    let receipt = store.get(&released.receipt_version_id).unwrap().unwrap();
    assert_eq!(receipt.security.effective(), Classification::Confidential);
    assert!(
        receipt
            .provenance
            .unwrap()
            .parents
            .contains(&report.version_id.0)
    );
}
