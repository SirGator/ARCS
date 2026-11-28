use super::*;
use std::cell::RefCell;

use crate::core::SubjectId;

thread_local! {
    static NOW: RefCell<String> = const { RefCell::new(String::new()) };
}

struct Time;
impl Clock for Time {
    fn now_rfc3339(&self) -> String {
        NOW.with(|cell| {
            let value = cell.borrow().clone();
            if value.is_empty() {
                "2026-11-28T08:00:00Z".to_string()
            } else {
                value
            }
        })
    }
}

fn set_now(value: &str) {
    NOW.with(|cell| *cell.borrow_mut() = value.to_string());
}

fn schemas() -> SchemaRegistry {
    SchemaRegistry::with_bundled_schemas().unwrap()
}

fn store() -> SqliteArtifactStore {
    SqliteArtifactStore::in_memory().unwrap()
}

fn service<'a>(store: &'a SqliteArtifactStore, schemas: &'a SchemaRegistry) -> LivenessService<'a> {
    LivenessService::new(store, schemas, &Time).with_max_age_seconds(30)
}

fn request(epoch: u64) -> HeartbeatRequest {
    HeartbeatRequest {
        host_id: "host-a".into(),
        epoch,
        sequence: 1,
        activity: HostActivity::Waiting,
        active_tasks: 0,
        waiting_tasks: 3,
        model_calls: 0,
    }
}

#[test]
fn writes_a_heartbeat_as_a_core_artifact() {
    set_now("2026-11-28T08:00:00Z");
    let schemas = schemas();
    let store = store();
    let service = service(&store, &schemas);

    let heartbeat = service.beat(&request(1)).unwrap();
    assert_eq!(heartbeat.host_id, "host-a");
    assert_eq!(heartbeat.epoch, 1);
    assert_eq!(heartbeat.sequence, 1);
    assert_eq!(heartbeat.activity, HostActivity::Waiting);
    assert_eq!(heartbeat.previous_epoch, None);

    let stored = store
        .current(
            &SubjectId("host-heartbeat:host-a".into()),
            &crate::core::SchemaId(SCHEMA.into()),
        )
        .unwrap()
        .expect("heartbeat is the current state of its subject");
    assert_eq!(stored.version_id, heartbeat.version_id);
}

#[test]
fn keeps_the_history_of_a_host_instance() {
    set_now("2026-11-28T08:00:00Z");
    let schemas = schemas();
    let store = store();
    let service = service(&store, &schemas);

    service.beat(&request(1)).unwrap();
    let mut second = request(1);
    second.sequence = 2;
    service.beat(&second).unwrap();

    let history = service.history("host-a").unwrap();
    assert_eq!(history.len(), 2);
    assert_eq!(history[0].sequence, 1);
    assert_eq!(history[1].sequence, 2);
}

#[test]
fn repeats_a_heartbeat_without_a_new_artifact() {
    set_now("2026-11-28T08:00:00Z");
    let schemas = schemas();
    let store = store();
    let service = service(&store, &schemas);

    let first = service.beat(&request(1)).unwrap();
    let mut repeat = request(1);
    repeat.sequence = 1;
    let again = service.beat(&repeat).unwrap();
    assert_eq!(again.version_id, first.version_id);
    assert_eq!(service.history("host-a").unwrap().len(), 1);
}

#[test]
fn rejects_a_reused_sequence_with_other_content() {
    set_now("2026-11-28T08:00:00Z");
    let schemas = schemas();
    let store = store();
    let service = service(&store, &schemas);

    service.beat(&request(1)).unwrap();
    let mut conflicting = request(1);
    conflicting.sequence = 1;
    conflicting.waiting_tasks = 9;
    let error = service.beat(&conflicting).unwrap_err();
    assert!(matches!(
        error,
        LivenessError::SequenceConflict { sequence: 1 }
    ));
}

#[test]
fn rejects_a_heartbeat_out_of_order() {
    set_now("2026-11-28T08:00:00Z");
    let schemas = schemas();
    let store = store();
    let service = service(&store, &schemas);

    let mut first = request(1);
    first.sequence = 5;
    service.beat(&first).unwrap();
    let mut older = request(1);
    older.sequence = 4;
    let error = service.beat(&older).unwrap_err();
    assert!(matches!(
        error,
        LivenessError::OutOfOrder {
            current_sequence: 5
        }
    ));
}

#[test]
fn refuses_a_waiting_state_with_running_inference() {
    set_now("2026-11-28T08:00:00Z");
    let schemas = schemas();
    let store = store();
    let service = service(&store, &schemas);

    let mut inconsistent = request(1);
    inconsistent.model_calls = 2;
    let error = service.beat(&inconsistent).unwrap_err();
    assert!(matches!(
        error,
        LivenessError::ActivityMismatch {
            activity: HostActivity::Waiting,
            active_tasks: 0,
            model_calls: 2,
        }
    ));
}

#[test]
fn refuses_a_waiting_state_with_active_tasks() {
    set_now("2026-11-28T08:00:00Z");
    let schemas = schemas();
    let store = store();
    let service = service(&store, &schemas);

    let mut inconsistent = request(1);
    inconsistent.active_tasks = 1;
    let error = service.beat(&inconsistent).unwrap_err();
    assert!(matches!(
        error,
        LivenessError::ActivityMismatch {
            activity: HostActivity::Waiting,
            active_tasks: 1,
            model_calls: 0,
        }
    ));
}

#[test]
fn a_working_host_may_report_model_calls() {
    set_now("2026-11-28T08:00:00Z");
    let schemas = schemas();
    let store = store();
    let service = service(&store, &schemas);

    let mut working = request(1);
    working.activity = HostActivity::Working;
    working.active_tasks = 2;
    working.model_calls = 4;
    let heartbeat = service.beat(&working).unwrap();
    assert_eq!(heartbeat.activity, HostActivity::Working);
    assert_eq!(heartbeat.model_calls, 4);
}

#[test]
fn a_new_instance_takes_a_new_epoch_and_fences_the_previous_one() {
    set_now("2026-11-28T08:00:00Z");
    let schemas = schemas();
    let store = store();
    let service = service(&store, &schemas);

    service.beat(&request(1)).unwrap();
    let epoch = service.open_epoch("host-a").unwrap();
    assert_eq!(epoch, 2);
    let takeover = service.beat(&request(epoch)).unwrap();
    assert_eq!(takeover.epoch, 2);
    assert_eq!(takeover.previous_epoch, Some(1));

    let mut outdated = request(1);
    outdated.sequence = 2;
    let error = service.beat(&outdated).unwrap_err();
    assert!(matches!(
        error,
        LivenessError::Superseded { current_epoch: 2 }
    ));
}

#[test]
fn a_restarted_instance_takes_a_new_epoch() {
    set_now("2026-11-28T08:00:00Z");
    let schemas = schemas();
    let store = store();
    let service = service(&store, &schemas);

    service.beat(&request(1)).unwrap();
    let epoch = service.open_epoch("host-a").unwrap();
    assert_eq!(epoch, 2);

    let heartbeat = service.beat(&request(epoch)).unwrap();
    assert_eq!(heartbeat.epoch, 2);
    assert_eq!(heartbeat.previous_epoch, Some(1));
}

#[test]
fn the_outdated_instance_may_not_write_after_the_takeover() {
    set_now("2026-11-28T08:00:00Z");
    let schemas = schemas();
    let store = store();
    let service = service(&store, &schemas);

    service.beat(&request(1)).unwrap();
    set_now("2026-11-28T08:05:00Z");
    let epoch = service.open_epoch("host-a").unwrap();
    service.beat(&request(epoch)).unwrap();

    let mut stale = request(1);
    stale.sequence = 2;
    let error = service.beat(&stale).unwrap_err();
    assert!(matches!(
        error,
        LivenessError::Superseded { current_epoch: 2 }
    ));
}

#[test]
fn judges_a_fresh_heartbeat_as_alive() {
    set_now("2026-11-28T08:00:00Z");
    let schemas = schemas();
    let store = store();
    let service = service(&store, &schemas);

    service.beat(&request(1)).unwrap();
    let status = service
        .status("host-a", "2026-11-28T08:00:10Z", 30)
        .unwrap();
    assert_eq!(status.liveness, Liveness::Alive);
    assert_eq!(status.age_seconds, Some(10));
    assert_eq!(status.activity, Some(HostActivity::Waiting));
    assert_eq!(status.waiting_tasks, 3);
}

#[test]
fn judges_an_old_heartbeat_as_stale() {
    set_now("2026-11-28T08:00:00Z");
    let schemas = schemas();
    let store = store();
    let service = service(&store, &schemas);

    service.beat(&request(1)).unwrap();
    let status = service
        .status("host-a", "2026-11-28T08:05:00Z", 30)
        .unwrap();
    assert_eq!(status.liveness, Liveness::Stale);
    assert_eq!(status.age_seconds, Some(300));
}

#[test]
fn reports_an_unknown_host_without_a_heartbeat() {
    set_now("2026-11-28T08:00:00Z");
    let schemas = schemas();
    let store = store();
    let service = service(&store, &schemas);

    let status = service
        .status("host-b", "2026-11-28T08:00:00Z", 30)
        .unwrap();
    assert_eq!(status.liveness, Liveness::Unknown);
    assert_eq!(status.epoch, None);
    assert_eq!(status.last_seen, None);
}

#[test]
fn rejects_an_unusable_host_identity() {
    set_now("2026-11-28T08:00:00Z");
    let schemas = schemas();
    let store = store();
    let service = service(&store, &schemas);

    assert!(matches!(
        service.beat(&HeartbeatRequest {
            host_id: "  ".into(),
            ..request(1)
        }),
        Err(LivenessError::Invalid(_))
    ));
    assert!(matches!(
        service.beat(&HeartbeatRequest {
            host_id: "host a".into(),
            ..request(1)
        }),
        Err(LivenessError::Invalid(_))
    ));
    assert!(matches!(
        service.beat(&HeartbeatRequest {
            host_id: "a".repeat(MAX_HOST_ID_BYTES + 1),
            ..request(1)
        }),
        Err(LivenessError::Invalid(_))
    ));
}

#[test]
fn rejects_an_epoch_below_one() {
    set_now("2026-11-28T08:00:00Z");
    let schemas = schemas();
    let store = store();
    let service = service(&store, &schemas);

    let error = service.beat(&request(0)).unwrap_err();
    assert!(matches!(error, LivenessError::Invalid(_)));
}

#[test]
fn a_heartbeat_of_another_host_is_not_read_as_this_host() {
    set_now("2026-11-28T08:00:00Z");
    let schemas = schemas();
    let store = store();
    let service = service(&store, &schemas);

    service.beat(&request(1)).unwrap();
    assert!(service.current("host-b").unwrap().is_none());
    assert!(service.history("host-b").unwrap().is_empty());
}
