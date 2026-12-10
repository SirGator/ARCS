use super::*;
use crate::core::{SystemClock, TrustLevel};
use crate::reasoning::test_support::Fixture;
use std::sync::atomic::Ordering;

#[test]
fn preparation_performs_no_external_work_and_replay_needs_no_worker() {
    let mut f = Fixture::new();
    let prepared = f.dispatch();
    assert_eq!(f.peer.calls.load(Ordering::Relaxed), 0);
    assert_eq!(
        InvocationService::new(&f.store, &f.schemas, &SystemClock)
            .lookup(&prepared.invocation.invocation_id)
            .unwrap()
            .unwrap()
            .status,
        InvocationStatus::Dispatched
    );
    let response = f.peer.propose_v2(prepared.invocation());
    let result = f
        .service()
        .finish(prepared, response.map_err(ReasoningError::AdapterCall))
        .unwrap();
    assert_eq!(result.candidates[0].trust.level, TrustLevel::Low);
    let count = f.store.len().unwrap();
    match f.prepare() {
        ReasoningPreparation::Complete(replay) => {
            assert_eq!(replay.result_version_id, result.result_version_id)
        }
        _ => panic!("cached result must not dispatch"),
    }
    assert_eq!(f.store.len().unwrap(), count);
    assert_eq!(f.peer.calls.load(Ordering::Relaxed), 1);
}

#[test]
fn stale_worker_cannot_commit_after_dispatch_was_recovered() {
    let mut f = Fixture::new();
    let old = f.dispatch();
    let old_response = f.peer.propose_v2(old.invocation()).unwrap();
    let current = f.dispatch();
    assert!(
        matches!(f.service().finish(old,Ok(old_response.clone())),Err(ReasoningError::Invocation(crate::runtime::InvocationError::InvalidState(message))) if message.contains("stale"))
    );
    f.service().finish(current, Ok(old_response)).unwrap();
}

#[test]
fn worker_adopts_a_recorded_failure_and_explicit_retry_keeps_the_invocation_id() {
    let mut f = Fixture::new();
    let original = f.dispatch();
    let id = original.invocation().invocation_id.clone();
    assert!(matches!(
        f.service().finish(
            original,
            Err(ReasoningError::AdapterCall(AdapterCallError::Timeout))
        ),
        Err(ReasoningError::AdapterCall(AdapterCallError::Timeout))
    ));
    let mut service = GeneralReasoningService {
        registry: &f.registry,
        schemas: &f.schemas,
        store: &f.store,
        ids: &mut f.ids,
        clock: &SystemClock,
    };
    assert!(matches!(
        service.prepare_for_worker(&f.peer, Fixture::request(), &[]),
        Err(ReasoningError::RecordedFailure(_))
    ));
    let mut changed = Fixture::request();
    changed.objective = "changed request".into();
    assert!(matches!(
        service.prepare_for_worker(&f.peer, changed, &[]),
        Err(ReasoningError::Invocation(
            crate::runtime::InvocationError::IdentityConflict(_)
        ))
    ));
    let retry = f.dispatch();
    assert_eq!(retry.invocation().invocation_id, id);
    let response = f.peer.propose_v2(retry.invocation()).unwrap();
    f.service().finish(retry, Ok(response)).unwrap();
    assert_eq!(f.peer.calls.load(Ordering::Relaxed), 1);
}

#[test]
fn revoked_grant_prevents_inflight_response_from_becoming_a_candidate() {
    let mut f = Fixture::new();
    let prepared = f.dispatch();
    let response = f.peer.propose_v2(prepared.invocation()).unwrap();
    let mut grant = Fixture::grant();
    grant.assigned_trust = TrustLevel::Low;
    let mut registry = AdapterRegistry::new();
    registry
        .register(f.peer.manifest.clone(), grant, &f.schemas, &f.store)
        .unwrap();
    f.registry = registry;
    assert!(
        matches!(f.service().finish(prepared,Ok(response)),Err(ReasoningError::InvalidReasoningRequest(message)) if message.contains("grant changed"))
    );
    assert!(
        f.store
            .committed_after(0)
            .unwrap()
            .iter()
            .all(|event| !event.artifact.artifact_type.ends_with("_candidate"))
    );
}

#[test]
fn the_result_reports_the_measured_consumption_of_the_call() {
    // Der Grant muss die gemeldeten Werte begrenzen, sonst weist der Core die
    // Antwort als Verstoß zurueck.
    let mut f = Fixture::with_grant(Fixture::grant_with_usage_limits());
    let mut request = Fixture::request();
    request.budget.max_iterations = Some(10);
    request.budget.max_output_tokens = Some(100);
    let prepared = match f.prepare_with(request) {
        ReasoningPreparation::Dispatch(prepared) => *prepared,
        _ => panic!("expected dispatch"),
    };
    let mut response = f.peer.propose_v2(prepared.invocation()).unwrap();
    response.trace.output_tokens = Some(42);
    response.trace.iterations = Some(3);
    let result = f.service().finish(prepared, Ok(response)).unwrap();

    assert_eq!(result.usage.output_tokens, Some(42));
    assert_eq!(result.usage.iterations, Some(3));
    assert!(
        result.usage.latency_ms.is_some(),
        "the host measures the runtime of the call"
    );
    assert!(
        result.usage.dispatched,
        "the core triggered the call for this result"
    );
}

#[test]
fn a_replayed_result_reports_no_further_dispatch() {
    let mut f = Fixture::new();
    let prepared = f.dispatch();
    let response = f.peer.propose_v2(prepared.invocation()).unwrap();
    let result = f.service().finish(prepared, Ok(response)).unwrap();
    assert!(result.usage.dispatched);

    // Die gespeicherte Antwort wird ohne neuen Aufruf wiedergegeben. Sie
    // bindet keine Ressourcen erneut.
    match f.prepare() {
        ReasoningPreparation::Complete(replay) => {
            assert_eq!(replay.result_version_id, result.result_version_id);
            assert!(
                !replay.usage.dispatched,
                "a replay must not claim a fresh dispatch"
            );
            assert_eq!(replay.usage.latency_ms, None);
            assert_eq!(
                crate::reasoning::attempts::completion_latency(
                    &f.store,
                    &f.schemas,
                    &crate::core::SystemClock,
                    &replay.result_version_id,
                )
                .unwrap(),
                result.usage.latency_ms,
            );
        }
        _ => panic!("cached result must not dispatch"),
    }
}

#[test]
fn an_unreported_consumption_stays_unreported() {
    let mut f = Fixture::new();
    let prepared = f.dispatch();
    let response = f.peer.propose_v2(prepared.invocation()).unwrap();
    let result = f.service().finish(prepared, Ok(response)).unwrap();

    assert_eq!(result.usage.output_tokens, None);
    assert_eq!(result.usage.iterations, None);
}
