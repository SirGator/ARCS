use super::*;
mod coverage;

use crate::core::{Artifact, SubjectId};

struct Time;
impl Clock for Time {
    fn now_rfc3339(&self) -> String {
        "2026-11-28T08:00:00Z".into()
    }
}

fn schemas() -> SchemaRegistry {
    SchemaRegistry::with_bundled_schemas().unwrap()
}

fn store() -> SqliteArtifactStore {
    SqliteArtifactStore::in_memory().unwrap()
}

fn sample(scope: ResourceScope, model_calls: u64, tokens: u64) -> ResourceSample {
    let mut sample = ResourceSample::new(scope);
    sample.model_calls = model_calls;
    sample.context_tokens = tokens;
    sample
}

fn budget(
    max_model_calls: u32,
    max_tokens: u64,
    max_cost_micros: u64,
    max_wall_clock_ms: u64,
) -> WorkBudget {
    WorkBudget {
        max_model_calls,
        max_tokens,
        max_cost_micros,
        max_wall_clock_ms,
    }
}

#[test]
fn reports_accumulate_and_keep_a_history() {
    let store = store();
    let schemas = schemas();
    let meter = ResourceMeter::new(&store, &schemas, &Time);
    let scope = ResourceScope::task("7");

    let first = meter.record(&sample(scope.clone(), 1, 100)).unwrap();
    assert_eq!(first.version, 1);
    assert_eq!(first.model_calls, 1);
    assert_eq!(first.context_tokens, 100);
    assert_eq!(first.samples, 1);

    let second = meter.record(&sample(scope.clone(), 2, 50)).unwrap();
    assert_eq!(second.version, 2);
    assert_eq!(second.model_calls, 3);
    assert_eq!(second.context_tokens, 150);
    assert_eq!(second.samples, 2);

    let history = meter.history(&scope).unwrap();
    assert_eq!(history.len(), 2);
    assert_eq!(history[0].model_calls, 1);
    assert_eq!(history[1].model_calls, 3);
    assert_eq!(history[1].version_id.0, format!("{}:v2", scope.subject().0));
}

#[test]
fn peaks_keep_the_highest_measurement() {
    let store = store();
    let schemas = schemas();
    let meter = ResourceMeter::new(&store, &schemas, &Time);
    let scope = ResourceScope::task("7");

    let mut high = ResourceSample::new(scope.clone());
    high.ram_bytes = Some(1_024);
    high.vram_bytes = Some(4_096);
    meter.record(&high).unwrap();

    let mut low = ResourceSample::new(scope.clone());
    low.ram_bytes = Some(512);
    low.vram_bytes = Some(1_024);
    let usage = meter.record(&low).unwrap();

    assert_eq!(usage.peak_ram_bytes, Some(1_024));
    assert_eq!(usage.peak_vram_bytes, Some(4_096));
}

#[test]
fn task_and_service_scopes_stay_separate() {
    let store = store();
    let schemas = schemas();
    let meter = ResourceMeter::new(&store, &schemas, &Time);

    meter
        .record(&sample(ResourceScope::task("7"), 1, 10))
        .unwrap();
    meter
        .record(&sample(ResourceScope::service("reasoning"), 5, 500))
        .unwrap();

    let task = meter.usage(&ResourceScope::task("7")).unwrap().unwrap();
    let service = meter
        .usage(&ResourceScope::service("reasoning"))
        .unwrap()
        .unwrap();
    assert_eq!(task.model_calls, 1);
    assert_eq!(service.model_calls, 5);
    assert_ne!(task.version_id.0, service.version_id.0);
}

#[test]
fn budget_reports_remaining_and_the_exceeded_dimension() {
    let store = store();
    let schemas = schemas();
    let meter = ResourceMeter::new(&store, &schemas, &Time);
    let scope = ResourceScope::task("7");

    meter.record(&sample(scope.clone(), 2, 100)).unwrap();

    let within = meter.check(&scope, &budget(4, 1_000, 0, 0)).unwrap();
    match within {
        BudgetVerdict::Within { remaining } => {
            assert_eq!(remaining.model_calls, Some(2));
            assert_eq!(remaining.context_tokens, Some(900));
            // Ohne eigene Grenze bleibt die Dimension unbegrenzt.
            assert_eq!(remaining.cost_micros, None);
            assert_eq!(remaining.wall_clock_ms, None);
        }
        other => panic!("unexpected verdict: {other:?}"),
    }

    let exceeded = meter.check(&scope, &budget(1, 1_000, 0, 0)).unwrap();
    match exceeded {
        BudgetVerdict::Exceeded {
            dimension,
            limit,
            used,
        } => {
            assert_eq!(dimension, BudgetDimension::ModelCalls);
            assert_eq!(limit, 1);
            assert_eq!(used, 2);
        }
        other => panic!("unexpected verdict: {other:?}"),
    }
    assert!(exceeded.is_exceeded());
}

#[test]
fn a_zero_limit_dimension_never_exceeds() {
    let store = store();
    let schemas = schemas();
    let meter = ResourceMeter::new(&store, &schemas, &Time);
    let scope = ResourceScope::task("7");

    meter.record(&sample(scope.clone(), 1_000, 1_000)).unwrap();
    let verdict = meter.check(&scope, &budget(0, 0, 0, 0)).unwrap();
    match verdict {
        BudgetVerdict::Within { remaining } => {
            assert_eq!(remaining.model_calls, None);
            assert_eq!(remaining.context_tokens, None);
        }
        other => panic!("unexpected verdict: {other:?}"),
    }
}

#[test]
fn checking_the_budget_does_not_change_the_stand() {
    let store = store();
    let schemas = schemas();
    let meter = ResourceMeter::new(&store, &schemas, &Time);
    let scope = ResourceScope::task("7");

    meter.record(&sample(scope.clone(), 1, 10)).unwrap();
    meter.check(&scope, &budget(1, 10, 0, 0)).unwrap();
    let usage = meter.usage(&scope).unwrap().unwrap();
    assert_eq!(usage.version, 1);
    assert_eq!(usage.samples, 1);
}

#[test]
fn an_invalid_report_is_rejected_and_writes_nothing() {
    let store = store();
    let schemas = schemas();
    let meter = ResourceMeter::new(&store, &schemas, &Time);

    let mut empty = ResourceSample::new(ResourceScope::task("7"));
    empty.scope.id = "   ".into();
    assert!(matches!(
        meter.record(&empty),
        Err(ResourceError::Invalid(_))
    ));

    let mut control = ResourceSample::new(ResourceScope::task("7"));
    control.scope.id = "task\n7".into();
    assert!(matches!(
        meter.record(&control),
        Err(ResourceError::Invalid(_))
    ));

    let mut reporter = ResourceSample::new(ResourceScope::task("7"));
    reporter.reported_by = Some("host\u{0}".into());
    assert!(matches!(
        meter.record(&reporter),
        Err(ResourceError::Invalid(_))
    ));

    assert!(meter.usage(&ResourceScope::task("7")).unwrap().is_none());
    assert!(meter.history(&ResourceScope::task("7")).unwrap().is_empty());
}

#[test]
fn an_unknown_scope_has_no_usage() {
    let store = store();
    let schemas = schemas();
    let meter = ResourceMeter::new(&store, &schemas, &Time);
    assert!(meter.usage(&ResourceScope::task("404")).unwrap().is_none());
    assert!(
        meter
            .history(&ResourceScope::task("404"))
            .unwrap()
            .is_empty()
    );
}

#[test]
fn a_foreign_artifact_in_the_same_slot_is_rejected() {
    let store = store();
    let schemas = schemas();
    let meter = ResourceMeter::new(&store, &schemas, &Time);
    let scope = ResourceScope::task("7");

    // Ein Artefakt mit gültigem Vertrag, aber fremder Identität darf den
    // Stand nicht als Messung anerkennen.
    let payload = serde_json::json!({
        "scope": {"kind": "task", "id": "7"},
        "context_tokens": 0,
        "model_calls": 999,
        "wall_clock_ms": 0,
        "operations": 0,
        "cost_micros": 0,
        "samples": 1
    });
    let foreign = Artifact {
        artifact_id: ArtifactId("resource:task:99".into()),
        version_id: VersionId("resource:task:99:v1".into()),
        version: 1,
        artifact_type: "resource_usage".into(),
        schema_id: SchemaId(SCHEMA_V1.into()),
        schema_version: 1,
        created_at: "2026-11-28T08:00:00Z".into(),
        created_by: Actor {
            actor_type: ActorType::System,
            id: PUBLISHER.into(),
        },
        source: Source {
            kind: SourceKind::Internal,
            reference: scope.subject().0,
        },
        trust: Trust {
            level: TrustLevel::High,
            source_class: SourceClass::System,
        },
        stream_key: scope.subject().0,
        subject: Some(scope.subject()),
        tags: vec![],
        payload,
        provenance: None,
        security: SecurityProfile::declared(Classification::Internal),
    };
    store.append_current_resolved(&foreign, &schemas).unwrap();

    assert!(matches!(
        meter.usage(&scope),
        Err(ResourceError::Invalid(_))
    ));
}

#[test]
fn an_artifact_of_another_producer_is_rejected() {
    let store = store();
    let schemas = schemas();
    let meter = ResourceMeter::new(&store, &schemas, &Time);
    let scope = ResourceScope::task("7");

    let payload = serde_json::json!({
        "scope": {"kind": "task", "id": "7"},
        "context_tokens": 0,
        "model_calls": 5,
        "wall_clock_ms": 0,
        "operations": 0,
        "cost_micros": 0,
        "samples": 1
    });
    let foreign = Artifact {
        artifact_id: ArtifactId(scope.subject().0.clone()),
        version_id: VersionId(format!("{}:v1", scope.subject().0)),
        version: 1,
        artifact_type: "resource_usage".into(),
        schema_id: SchemaId(SCHEMA_V1.into()),
        schema_version: 1,
        created_at: "2026-11-28T08:00:00Z".into(),
        created_by: Actor {
            actor_type: ActorType::System,
            id: "arcs.foreign".into(),
        },
        source: Source {
            kind: SourceKind::Internal,
            reference: scope.subject().0,
        },
        trust: Trust {
            level: TrustLevel::High,
            source_class: SourceClass::System,
        },
        stream_key: scope.subject().0,
        subject: Some(scope.subject()),
        tags: vec![],
        payload,
        provenance: None,
        security: SecurityProfile::declared(Classification::Internal),
    };
    store.append_current_resolved(&foreign, &schemas).unwrap();

    assert!(matches!(
        meter.usage(&scope),
        Err(ResourceError::Invalid(_))
    ));
}

#[test]
fn concurrent_reports_keep_every_sample() {
    let path = std::env::temp_dir().join(format!(
        "arcs-resources-{}-{:?}.db",
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = std::fs::remove_file(&path);
    {
        let store = SqliteArtifactStore::open(&path).unwrap();
        let schemas = schemas();
        let meter = ResourceMeter::new(&store, &schemas, &Time);
        meter
            .record(&sample(ResourceScope::task("7"), 1, 10))
            .unwrap();
    }

    let mut handles = Vec::new();
    for worker in 0..2u64 {
        let path = path.clone();
        handles.push(std::thread::spawn(move || {
            let store = SqliteArtifactStore::open(&path).unwrap();
            let schemas = schemas();
            let meter = ResourceMeter::new(&store, &schemas, &Time);
            for _ in 0..5 {
                meter
                    .record(&sample(ResourceScope::task("7"), 1, 10))
                    .unwrap();
            }
            worker
        }));
    }
    for handle in handles {
        handle.join().unwrap();
    }

    let store = SqliteArtifactStore::open(&path).unwrap();
    let schemas = schemas();
    let meter = ResourceMeter::new(&store, &schemas, &Time);
    let usage = meter.usage(&ResourceScope::task("7")).unwrap().unwrap();
    assert_eq!(usage.model_calls, 11);
    assert_eq!(usage.samples, 11);
    assert_eq!(usage.context_tokens, 110);
    let _ = std::fs::remove_file(&path);
}

#[test]
fn the_subject_of_a_scope_is_stable() {
    assert_eq!(
        ResourceScope::task("7").subject().0,
        SubjectId("resource:task:7".into()).0
    );
    assert_eq!(
        ResourceScope::service("reasoning").subject().0,
        "resource:service:reasoning"
    );
}

#[test]
fn runtime_task_scopes_accept_full_runtime_ids_and_keep_legacy_scopes_separate() {
    let store = store();
    let schemas = schemas();
    let meter = ResourceMeter::new(&store, &schemas, &Time);
    let runtime = "a:".repeat(MAX_SCOPE_ID_BYTES / 2);
    let scope = ResourceScope::runtime_task(&runtime, u64::MAX);
    meter.record(&sample(scope.clone(), 2, 20)).unwrap();
    let legacy = scope.payload_scope();
    assert_ne!(scope.subject(), legacy.subject());
    assert!(meter.usage(&legacy).unwrap().is_none());
    let result = meter.usage(&scope).unwrap().unwrap();
    assert_eq!(result.scope, scope);
    assert_eq!(result.context_tokens, 20);
}

#[test]
fn paired_sample_extends_existing_task_and_service_versions() {
    let store = store();
    let schemas = schemas();
    let meter = ResourceMeter::new(&store, &schemas, &Time);
    let task = ResourceScope::runtime_task("host-a", 7);
    let service = ResourceScope::service("host-a");

    let first_task = meter.record(&sample(task.clone(), 1, 10)).unwrap();
    let mut previous = sample(service.clone(), 3, 60);
    previous.ram_bytes = Some(4096);
    let first_service = meter.record(&previous).unwrap();
    let second_service = meter.record(&previous).unwrap();

    let mut delta = sample(task.clone(), 1, 40);
    delta.cost_micros = 25;
    delta.operations = 2;
    delta.wall_clock_ms = 80;
    delta.ram_bytes = Some(1024);
    delta.vram_bytes = Some(2048);
    let (task_result, service_result) = meter.record_task_and_service(&delta, &service).unwrap();

    assert_eq!(task_result.scope, task);
    assert_eq!(task_result.version_id.0, format!("{}:v2", task.subject().0));
    assert_eq!(task_result.context_tokens, 50);
    assert_eq!(task_result.model_calls, 2);
    assert_eq!(task_result.peak_ram_bytes, Some(1024));
    assert_eq!(service_result.scope, service);
    assert_eq!(
        service_result.version_id.0,
        format!("{}:v3", service.subject().0)
    );
    assert_eq!(service_result.context_tokens, 160);
    assert_eq!(service_result.model_calls, 7);
    assert_eq!(service_result.peak_ram_bytes, Some(4096));
    for result in [&task_result, &service_result] {
        assert_eq!(result.samples, result.version);
        assert_eq!(result.operations, 2);
        assert_eq!(result.cost_micros, 25);
        assert_eq!(result.wall_clock_ms, 80);
        assert_eq!(result.peak_vram_bytes, Some(2048));
        assert_eq!(meter.usage(&result.scope).unwrap().as_ref(), Some(result));
    }
    assert_eq!(meter.history(&task).unwrap(), vec![first_task, task_result]);
    assert_eq!(
        meter.history(&service).unwrap(),
        vec![first_service, second_service, service_result]
    );
}

#[test]
fn conflicting_service_version_rolls_back_the_task_append() {
    let store = store();
    let schemas = schemas();
    let meter = ResourceMeter::new(&store, &schemas, &Time);
    let task = ResourceScope::runtime_task("host-a", 7);
    let service = ResourceScope::service("host-a");
    let task_sample = sample(task.clone(), 1, 10);
    let service_sample = sample(service.clone(), 1, 10);
    let task_before = meter.record(&task_sample).unwrap();
    let service_before = meter.record(&service_sample).unwrap();

    // Reserve the immutable service version without advancing its current pointer.
    // The pair passes both current-head comparisons and collides during the second append.
    let shadow = meter
        .build(
            &accumulate(
                Some(&service_before),
                &service_sample,
                ResourceObservations::default(),
            ),
            store.get(&service_before.version_id).unwrap().as_ref(),
        )
        .unwrap();
    store.append(&shadow, &schemas).unwrap();
    let cursor = store.latest_sequence().unwrap();
    let service_history = meter.history(&service).unwrap();

    let error = meter
        .record_task_and_service(&task_sample, &service)
        .unwrap_err();
    assert!(matches!(
        error,
        ResourceError::Store(StoreError::VersionConflict {
            expected: 3,
            actual: 2
        })
    ));
    assert_eq!(store.latest_sequence().unwrap(), cursor);
    assert_eq!(meter.usage(&task).unwrap().as_ref(), Some(&task_before));
    assert_eq!(meter.history(&task).unwrap(), vec![task_before]);
    assert_eq!(meter.usage(&service).unwrap(), Some(service_before));
    assert_eq!(meter.history(&service).unwrap(), service_history);
}

#[test]
fn paired_sample_rejects_reversed_or_invalid_scopes_before_writing() {
    let store = store();
    let schemas = schemas();
    let meter = ResourceMeter::new(&store, &schemas, &Time);
    let task = ResourceScope::runtime_task("host", 1);
    let service = ResourceScope::service("host");
    for (first, second) in [
        (service.clone(), task.clone()),
        (task.clone(), task.clone()),
        (service.clone(), service),
        (task, ResourceScope::service(" ")),
    ] {
        let result = meter.record_task_and_service(&sample(first, 1, 10), &second);
        assert!(matches!(result, Err(ResourceError::Invalid(_))));
    }
    assert!(store.is_empty().unwrap());
}

#[test]
fn concurrent_tasks_share_one_service_total_after_reopening() {
    let path = std::env::temp_dir().join(format!(
        "arcs-meter-pairs-{}-{}.sqlite",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let schemas = schemas();
    let service = ResourceScope::service("host-a");
    // Open both writer connections before launching the workers. They own independent SQLite transactions.
    let writers: Vec<_> = (0..2)
        .map(|_| SqliteArtifactStore::open(&path).unwrap())
        .collect();
    let barrier = std::sync::Barrier::new(writers.len());
    std::thread::scope(|threads| {
        let mut handles = Vec::new();
        for (index, store) in writers.into_iter().enumerate() {
            let schemas = &schemas;
            let service = &service;
            let barrier = &barrier;
            handles.push(threads.spawn(move || {
                let meter = ResourceMeter::new(&store, schemas, &Time);
                let number = index as u64 + 1;
                let delta = sample(
                    ResourceScope::runtime_task("host-a", number),
                    1,
                    number * 10,
                );
                barrier.wait();
                for _ in 0..3 {
                    meter.record_task_and_service(&delta, service).unwrap();
                }
            }));
        }
        for handle in handles {
            handle.join().unwrap();
        }
    });
    let store = SqliteArtifactStore::open(&path).unwrap();
    let meter = ResourceMeter::new(&store, &schemas, &Time);
    for sequence in 1..=2 {
        let task = ResourceScope::runtime_task("host-a", sequence);
        let usage = meter.usage(&task).unwrap().unwrap();
        assert_eq!(usage.samples, 3);
        assert_eq!(usage.model_calls, 3);
        assert_eq!(usage.context_tokens, 30 * sequence);
        assert_eq!(meter.history(&task).unwrap().len(), 3);
    }
    let history = meter.history(&service).unwrap();
    assert_eq!(history.len(), 6);
    let usage = meter.usage(&service).unwrap().unwrap();
    assert_eq!(usage.context_tokens, 90);
    assert_eq!(usage.coverage.context_tokens, 6);
    assert_eq!(usage.model_calls, 6);
    assert_eq!(usage.samples, 6);
    assert_eq!(usage.version, 6);
    assert_eq!(history.last(), Some(&usage));
    drop(store);
    std::fs::remove_file(path).unwrap();
}

mod budget_coverage;
