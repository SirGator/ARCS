use super::*;
use crate::runtime::resources::{self, ResourceObservations, ResourceSample};

#[test]
fn the_first_v2_receipt_continues_the_v1_sequence_and_classification() {
    let schemas = schemas();
    let scratch = store();
    let target = store();
    let request = query(authority("operator", vec![], Classification::Internal));
    let template = release(&schemas, &scratch, &request).unwrap();
    let mut legacy = scratch.get(&template.receipt_version_id).unwrap().unwrap();
    legacy.schema_id = SchemaId(SCHEMA_V1.into());
    legacy.schema_version = 1;
    legacy.security = SecurityProfile::declared(Classification::Restricted);
    legacy.payload["estimates"] = json!([{
        "scope": "task:old", "context_tokens": 0, "wall_clock_ms": 0, "cost_micros": 0, "model_calls": 1
    }]);
    target.append_current_resolved(&legacy, &schemas).unwrap();

    let result = release(&schemas, &target, &request).unwrap();
    let receipt = target.get(&result.receipt_version_id).unwrap().unwrap();
    assert_eq!(receipt.schema_id.0, SCHEMA);
    assert_eq!(receipt.artifact_id, legacy.artifact_id);
    assert_eq!(receipt.version, 2);
    assert_eq!(receipt.security.effective(), Classification::Restricted);
    let original = target.get(&legacy.version_id).unwrap().unwrap();
    let released: ReleasePayload = serde_json::from_value(original.payload).unwrap();
    assert!(released.estimates[0].coverage.is_none());
}

#[test]
fn estimates_release_legacy_and_measured_zero_coverage_only_for_the_authorized_head() {
    let schemas = schemas();
    let scratch = store();
    let target = store();
    let scope = ResourceScope::runtime_task("host-a", 1);
    let sample = ResourceSample::new(scope.clone());
    ResourceMeter::new(&scratch, &schemas, &Time)
        .record(&sample)
        .unwrap();
    let mut old = ResourceMeter::current_artifact(&scratch, &scope)
        .unwrap()
        .unwrap();
    old.schema_id = SchemaId(resources::SCHEMA_V1.into());
    old.schema_version = 1;
    old.payload.as_object_mut().unwrap().remove("coverage");
    target.append_current_resolved(&old, &schemas).unwrap();
    context(&target, &schemas, draft("operator", 1), &[]);
    let request = query(authority("operator", vec![], Classification::Internal));
    let historical = release(&schemas, &target, &request).unwrap();
    let legacy = historical.estimates[0].coverage.as_ref().unwrap();
    assert_eq!((legacy.samples, legacy.legacy_samples), (1, 1));
    assert_eq!(
        (
            legacy.context_tokens,
            legacy.wall_clock_ms,
            legacy.cost_micros
        ),
        (0, 0, 0)
    );

    let meter = ResourceMeter::new(&target, &schemas, &Time);
    meter
        .record_observed(
            &sample,
            ResourceObservations {
                context_tokens: true,
                cost_micros: true,
                ..Default::default()
            },
        )
        .unwrap();
    let mixed = release(&schemas, &target, &request).unwrap();
    let estimate = &mixed.estimates[0];
    assert_eq!((estimate.context_tokens, estimate.cost_micros), (0, 0));
    assert_eq!(
        estimate.coverage,
        Some(ReleasedCoverage {
            samples: 2,
            legacy_samples: 1,
            context_tokens: 1,
            wall_clock_ms: 0,
            cost_micros: 1,
        })
    );
    let mut current = ResourceMeter::current_artifact(&target, &scope)
        .unwrap()
        .unwrap();
    let receipt = target.get(&mixed.receipt_version_id).unwrap().unwrap();
    assert_eq!(
        receipt.payload["estimates"][0],
        serde_json::to_value(estimate).unwrap()
    );
    assert!(
        receipt
            .provenance
            .unwrap()
            .parents
            .contains(&current.version_id.0)
    );

    // The superseded V1 measurement is visible, the current V2 measurement is not.
    current.version += 1;
    current.version_id = VersionId(format!("{}:v{}", current.artifact_id.0, current.version));
    current.security.purpose = Some("billing".into());
    current.security.declared = Some(Classification::Confidential);
    target.append_current_resolved(&current, &schemas).unwrap();
    let hidden = release(&schemas, &target, &request).unwrap();
    assert_eq!(hidden.entries.len(), 1);
    assert!(hidden.estimates.is_empty());
    let receipt = target.get(&hidden.receipt_version_id).unwrap().unwrap();
    assert_eq!(receipt.payload["estimates"], json!([]));
    assert_eq!(
        receipt.provenance.unwrap().parents,
        [hidden.entries[0].context_version.clone()]
    );

    // A real subsequent measurement must retain both restrictions in the released view.
    let updated = meter.record(&sample).unwrap();
    let mut after = request;
    after.authority.max_classification = Classification::Confidential;
    assert!(
        release(&schemas, &target, &after)
            .unwrap()
            .estimates
            .is_empty()
    );
    after.purpose = "billing".into();
    after.authority.max_classification = Classification::Internal;
    assert!(
        release(&schemas, &target, &after)
            .unwrap()
            .estimates
            .is_empty()
    );
    after.authority.max_classification = Classification::Confidential;
    let visible = release(&schemas, &target, &after).unwrap();
    assert_eq!(visible.estimates.len(), 1);
    assert_eq!(visible.estimates[0].coverage.as_ref().unwrap().samples, 3);
    let receipt = target.get(&visible.receipt_version_id).unwrap().unwrap();
    assert!(
        receipt
            .provenance
            .unwrap()
            .parents
            .contains(&updated.version_id.0)
    );
}
