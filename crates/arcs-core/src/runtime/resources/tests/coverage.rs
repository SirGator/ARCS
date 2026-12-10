use super::*;
use serde_json::json;

#[test]
fn task_and_service_distinguish_zero_missing_and_positive_samples() {
    let store = store();
    let schemas = schemas();
    let meter = ResourceMeter::new(&store, &schemas, &Time);
    let scope = ResourceScope::runtime_task("host", 9);
    let service = ResourceScope::service("host");
    let mut sample = ResourceSample::new(scope.clone());
    meter.record_task_and_service(&sample, &service).unwrap();
    let (zero, _) = meter
        .record_task_and_service_observed(
            &sample,
            &service,
            ResourceObservations {
                wall_clock_ms: true,
                cost_micros: true,
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(
        zero.coverage,
        ResourceCoverage {
            wall_clock_ms: 1,
            cost_micros: 1,
            ..Default::default()
        }
    );
    assert_eq!(
        (zero.context_tokens, zero.wall_clock_ms, zero.cost_micros),
        (0, 0, 0)
    );
    sample.context_tokens = 13;
    sample.cost_micros = 4;
    let (task, shared) = meter.record_task_and_service(&sample, &service).unwrap();
    for usage in [task, shared] {
        assert_eq!(usage.samples, 3);
        assert_eq!(
            usage.coverage,
            ResourceCoverage {
                context_tokens: 1,
                wall_clock_ms: 1,
                cost_micros: 2,
                legacy_samples: 0,
            }
        );
        assert_eq!(
            (usage.context_tokens, usage.wall_clock_ms, usage.cost_micros),
            (13, 0, 4)
        );
        assert_eq!(meter.usage(&usage.scope).unwrap().unwrap(), usage);
        assert_eq!(
            serde_json::from_value::<ResourceUsage>(serde_json::to_value(&usage).unwrap()).unwrap(),
            usage
        );
    }
}

pub(super) fn legacy_artifact(meter: &ResourceMeter<'_>, scope: &ResourceScope) -> Artifact {
    let mut sample = sample(scope.clone(), 1, 23);
    sample.cost_micros = 10;
    let mut artifact = meter
        .prepare(&sample, ResourceObservations::default())
        .unwrap()
        .artifact;
    artifact.schema_id = SchemaId(SCHEMA_V1.into());
    artifact.schema_version = 1;
    artifact.payload.as_object_mut().unwrap().remove("coverage");
    artifact
}

#[test]
fn a_schema_bound_v1_history_keeps_its_identity_and_unknown_coverage() {
    let store = store();
    let schemas = schemas();
    let scope = ResourceScope::runtime_task("older-runtime", 7);
    let mut legacy_schema = SchemaRegistry::new();
    legacy_schema
        .register_json(include_str!(
            "../../../../schemas/v1/resource-usage.schema.json"
        ))
        .unwrap();
    store.bind_schemas(&legacy_schema).unwrap();
    let meter = ResourceMeter::new(&store, &schemas, &Time);
    let prior = legacy_artifact(&meter, &scope);
    store
        .append_current_resolved(&prior, &legacy_schema)
        .unwrap();
    store.bind_schemas(&schemas).unwrap();
    let old = meter.usage(&scope).unwrap().unwrap();
    assert_eq!(
        old.coverage,
        ResourceCoverage {
            legacy_samples: 1,
            ..Default::default()
        }
    );
    let mut serialized = serde_json::to_value(&old).unwrap();
    serialized.as_object_mut().unwrap().remove("coverage");
    assert_eq!(
        serde_json::from_value::<ResourceUsage>(serialized.clone()).unwrap(),
        old
    );
    serialized["extra"] = json!(true);
    assert!(serde_json::from_value::<ResourceUsage>(serialized).is_err());

    let new = meter
        .record_observed(
            &ResourceSample::new(scope.clone()),
            ResourceObservations {
                context_tokens: true,
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(
        new.coverage,
        ResourceCoverage {
            context_tokens: 1,
            legacy_samples: 1,
            ..Default::default()
        }
    );
    assert_eq!(
        (new.samples, new.context_tokens, new.cost_micros),
        (2, 23, 10)
    );
    assert_eq!(meter.history(&scope).unwrap(), [old, new.clone()]);
    let artifact = ResourceMeter::current_artifact(&store, &scope)
        .unwrap()
        .unwrap();
    assert_eq!(artifact.schema_id.0, SCHEMA);
    assert_eq!(artifact.artifact_id, prior.artifact_id);
    assert_eq!(artifact.version, 2);
    assert_eq!(artifact.provenance.unwrap().parents, [prior.version_id.0]);
    assert_eq!(artifact.version_id, new.version_id);
}

#[test]
fn a_changed_legacy_head_fences_the_first_v2_append() {
    let store = store();
    let schemas = schemas();
    let scope = ResourceScope::service("host");
    let meter = ResourceMeter::new(&store, &schemas, &Time);
    let mut prior = legacy_artifact(&meter, &scope);
    store.append_current_resolved(&prior, &schemas).unwrap();
    let sample = ResourceSample::new(scope.clone());
    let prepared = meter
        .prepare(&sample, ResourceObservations::default())
        .unwrap();
    prior.version = 2;
    prior.version_id = VersionId(format!("{}:v2", prior.artifact_id.0));
    prior.payload["samples"] = json!(2);
    store.append_current_resolved(&prior, &schemas).unwrap();
    assert!(matches!(
        store.append_current_compared(&[prepared.artifact], &schemas, &prepared.expected),
        Err(StoreError::IdempotencyConflict)
    ));
    let usage = meter.record(&sample).unwrap();
    assert_eq!(
        (usage.version, usage.samples, usage.coverage.legacy_samples),
        (3, 3, 2)
    );
}

#[test]
fn inconsistent_or_untrusted_v2_coverage_cannot_fall_back_to_a_legacy_head() {
    let store = store();
    let schemas = schemas();
    let scope = ResourceScope::task("7");
    let meter = ResourceMeter::new(&store, &schemas, &Time);
    store
        .append_current_resolved(&legacy_artifact(&meter, &scope), &schemas)
        .unwrap();
    let sample = ResourceSample::new(scope.clone());
    let mut next = meter
        .prepare(&sample, ResourceObservations::default())
        .unwrap()
        .artifact;
    let mut incomplete = next.clone();
    incomplete
        .payload
        .as_object_mut()
        .unwrap()
        .remove("coverage");
    assert!(ResourceMeter::parse(&incomplete, &scope).is_err());
    next.payload["coverage"]["cost_micros"] = json!(2); // Only one post-v1 sample.
    store.append_current_resolved(&next, &schemas).unwrap();
    assert!(meter.usage(&scope).is_err());
    assert!(meter.record(&sample).is_err());
    next.created_by.id = "foreign".into();
    next.payload["coverage"]["cost_micros"] = json!(0);
    assert!(ResourceMeter::parse(&next, &scope).is_err());
    next.created_by.id = PUBLISHER.into();
    next.trust.level = TrustLevel::Low;
    assert!(ResourceMeter::parse(&next, &scope).is_err());
    next.trust.level = TrustLevel::High;
    next.source.reference = "foreign".into();
    assert!(ResourceMeter::parse(&next, &scope).is_err());
}

#[test]
fn usage_reports_and_artifacts_reject_impossible_coverage() {
    let store = store();
    let schemas = schemas();
    let scope = ResourceScope::task("7");
    let meter = ResourceMeter::new(&store, &schemas, &Time);
    let usage = meter.record(&ResourceSample::new(scope.clone())).unwrap();
    let artifact = store.get(&usage.version_id).unwrap().unwrap();
    for field in ["context_tokens", "wall_clock_ms", "cost_micros"] {
        let mut wire = serde_json::to_value(&usage).unwrap();
        let mut stored = artifact.clone();
        wire[field] = json!(1);
        stored.payload[field] = json!(1);
        assert!(serde_json::from_value::<ResourceUsage>(wire.clone()).is_err());
        assert!(ResourceMeter::parse(&stored, &scope).is_err());
        wire["coverage"][field] = json!(2);
        stored.payload["coverage"][field] = json!(2);
        assert!(serde_json::from_value::<ResourceUsage>(wire).is_err());
        assert!(ResourceMeter::parse(&stored, &scope).is_err());
    }
}

#[test]
fn each_side_of_a_paired_write_retains_its_purpose_and_protection_across_schema_versions() {
    let store = store();
    let schemas = schemas();
    let meter = ResourceMeter::new(&store, &schemas, &Time);
    let task = ResourceScope::runtime_task("host", 1);
    let service = ResourceScope::service("host");
    let scopes = [
        (&task, "billing", "finance", Classification::Confidential),
        (&service, "capacity", "operations", Classification::Public),
    ];
    for (scope, purpose, owner, level) in scopes {
        let mut old = legacy_artifact(&meter, scope);
        old.security = SecurityProfile {
            purpose: Some(purpose.into()),
            owner: Some(owner.into()),
            ..SecurityProfile::declared(level)
        };
        store.append_current_resolved(&old, &schemas).unwrap();
    }

    for version in [2, 3] {
        meter
            .record_task_and_service(&sample(task.clone(), 1, 5), &service)
            .unwrap();
        for (scope, purpose, owner, level) in scopes {
            let current = ResourceMeter::current_artifact(&store, scope)
                .unwrap()
                .unwrap();
            assert_eq!(current.version, version);
            assert_eq!(current.security.purpose.as_deref(), Some(purpose));
            assert_eq!(current.security.owner.as_deref(), Some(owner));
            assert_eq!(
                current.security.effective(),
                level.strongest(Classification::Internal)
            );
        }
    }
}
