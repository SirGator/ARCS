use super::{Fixture, plan_support, reopen, wait_for_marker};
use arcs::core::{Actor, ActorType};
use arcs_host::Host;
use arcs_host::task_runtime::TaskRuntime;
use arcs_host::task_runtime::suspension::{TaskChange, TaskControlCommand};
use serde_json::json;
use std::time::{Duration, Instant};

// Deliberate file gates span many real SQLite transactions on a shared CI runner.
const GATE_TIMEOUT_MS: u64 = 180_000;

fn gated_peer(f: &Fixture, id: &str, mode: &str) {
    f.peer(id, mode, false);
    let name = format!("{id}-grant.json");
    let mut grant = f.read(&name);
    grant["reasoning_limits_v2"]["resources"]["max_runtime_ms"] = json!(GATE_TIMEOUT_MS);
    f.write(&name, grant);
    let mut host = f.read("host.json");
    let adapter = host["adapters"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|adapter| adapter["grant_file"] == name)
        .unwrap();
    adapter["timeout_ms"] = json!(GATE_TIMEOUT_MS);
    f.write("host.json", host);
}

fn occupied_single_lane() -> Fixture {
    let f = Fixture::new();
    gated_peer(&f, "shared", "gate_each");
    let mut profile = f.read("shared.json");
    profile["signal_reply"] = json!(true);
    f.write("shared.json", profile);
    // One durable input admits one task per route. All arrivals are finished
    // before the gate opens, including the low-priority competitor.
    f.route("holder", "shared");
    for index in 0..10 {
        f.route(&format!("interactive-{index}"), "shared");
    }
    f.route("background", "shared");
    let mut config = f.read("runtime.json");
    config["max_jobs_per_tick"] = json!(1);
    config["max_concurrent_reasoning"] = json!(1);
    for route in config["routes"].as_array_mut().unwrap() {
        route["objective"] = route["id"].clone();
        route["budget"]["max_runtime_ms"] = json!(GATE_TIMEOUT_MS);
        route["task_budget"] = json!({"max_model_calls":1});
        if route["id"] != "background" {
            route["priority"] = json!(3);
        }
        if route["id"] != "holder" {
            route["activation"] = json!({"kind":"at_time","unix_ms":2000});
        }
    }
    f.write("runtime.json", config);
    f
}

fn physical_order(f: &Fixture) -> Vec<String> {
    let db = rusqlite::Connection::open(f.directory.join("shared.sqlite")).unwrap();
    let mut query = db.prepare(
        "SELECT json_extract(r.input,'$.objective') FROM attempts a JOIN results r ON r.id=a.id ORDER BY a.rowid"
    ).unwrap();
    query
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

fn tick_while_occupied(host: &mut Host, runtime: &mut TaskRuntime, f: &Fixture, ordinal: usize) {
    // Put the ordinary wheel's low turn inside physical execution. The next
    // physical admission must depend on actual starts even in this phase.
    let before = runtime.report(0).unwrap().dispatch.classes[0].selections;
    for _ in 0..15 {
        let tick = runtime.tick_at(host, 2000).unwrap();
        assert!(tick.failed.is_empty());
        if runtime.report(0).unwrap().dispatch.classes[0].selections > before {
            break;
        }
    }
    assert!(
        runtime.report(0).unwrap().dispatch.classes[0].selections > before,
        "no low-priority selection while physical admission {ordinal} was held"
    );
    assert_eq!(f.count("shared", "attempts"), ordinal as i64);
}

fn wait_for_next_call(f: &Fixture, host: &mut Host, runtime: &mut TaskRuntime, ordinal: usize) {
    let deadline = Instant::now() + Duration::from_secs(30);
    let marker = f.directory.join(format!("shared.{ordinal}.started"));
    while !marker.exists() {
        let tick = runtime.tick_at(host, 2000).unwrap();
        assert!(tick.failed.is_empty(), "{:?}", tick.failed);
        assert!(
            Instant::now() < deadline,
            "missing physical admission {ordinal}"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn an_admitted_background_request_gets_a_physical_call_under_continuous_interactive_contention() {
    check_shared_lane_progress(false);
}

#[test]
fn reopening_the_same_journal_preserves_progress_on_the_shared_lane() {
    check_shared_lane_progress(true);
}

fn check_shared_lane_progress(reopen_after_admission: bool) {
    let f = occupied_single_lane();
    let (mut host, mut runtime) = f.open();
    host.poll_inputs().unwrap();
    runtime.tick_at(&mut host, 1000).unwrap();
    wait_for_marker(&f, "shared.1.started");
    assert_eq!(physical_order(&f), ["holder"]);
    assert_eq!(runtime.report(0).unwrap().pending_jobs, 12);

    // Eight high starts may precede the low start. The initial uncontended
    // holder is deliberately excluded. Keep every other case runnable.
    for ordinal in 1..=9 {
        if reopen_after_admission {
            // The host still owns its physical worker. A new task runtime must
            // reconstruct contenders and preserve the physical admission wheel.
            drop(runtime);
            runtime = reopen(&f, &host);
        }
        tick_while_occupied(&mut host, &mut runtime, &f, ordinal);
        f.release(&format!("shared.{ordinal}"));
        wait_for_marker(&f, &format!("shared.{ordinal}.emitted"));
        wait_for_next_call(&f, &mut host, &mut runtime, ordinal + 1);
        if physical_order(&f).last().unwrap() == "background" {
            break;
        }
    }
    let order = physical_order(&f);
    let dispatch = runtime.report(0).unwrap().dispatch;
    // Open all remaining gates before reporting a possible fairness failure.
    for ordinal in 1..=12 {
        f.release(&format!("shared.{ordinal}"));
    }
    assert!(
        order
            .iter()
            .skip(1)
            .take(9)
            .any(|route| route == "background"),
        "physical order {order:?}; low-priority scheduler selections {}",
        dispatch.classes[0].selections
    );
    plan_support::until(&mut host, &mut runtime, |r| {
        r.report(0).unwrap().ready_for_review == 12
    });
    assert_eq!(f.count("shared", "attempts"), 12);
    host.shutdown().unwrap();
}

fn control_waiter(
    runtime: &mut TaskRuntime,
    host: &mut Host,
    sequence: u64,
    revision: u64,
    change: TaskChange,
) {
    runtime
        .control_task(
            host,
            TaskControlCommand {
                sequence,
                expected_revision: revision,
                command_id: format!("control-contender-{revision}"),
                operator: Actor {
                    actor_type: ActorType::Human,
                    id: "operator".into(),
                },
                reason: "control waiting background work".into(),
                change,
            },
        )
        .unwrap();
}

fn settle_with_background_stopped(change: TaskChange) -> (Fixture, Host, TaskRuntime, u64) {
    let f = occupied_single_lane();
    let (mut host, mut runtime) = f.open();
    host.poll_inputs().unwrap();
    runtime.tick_at(&mut host, 1000).unwrap();
    wait_for_marker(&f, "shared.1.started");
    tick_while_occupied(&mut host, &mut runtime, &f, 1);
    let db = rusqlite::Connection::open(f.directory.join("runtime.sqlite")).unwrap();
    // Control the request only after it has already tried to use the occupied slot.
    let sequence: i64 = db
        .query_row(
            "SELECT j.sequence FROM runtime_jobs j JOIN runtime_reasoning_requests r ON r.sequence=j.sequence WHERE j.route_id='background' AND j.state='running' AND r.abandoned=0",
            [],
            |row| row.get(0),
        )
        .unwrap();
    control_waiter(&mut runtime, &mut host, sequence as u64, 0, change);
    for ordinal in 1..=12 {
        f.release(&format!("shared.{ordinal}"));
    }
    plan_support::until(&mut host, &mut runtime, |r| {
        r.report(0).unwrap().ready_for_review == 11
    });
    assert_eq!(f.count("shared", "attempts"), 11);
    assert!(physical_order(&f).iter().all(|route| route != "background"));
    (f, host, runtime, sequence as u64)
}

#[test]
fn cancelling_a_waiting_background_request_leaves_the_solver_available_to_interactive_work() {
    let (_f, mut host, runtime, _) = settle_with_background_stopped(TaskChange::Cancel);
    assert_eq!(runtime.report(0).unwrap().cancelled_jobs, 1);
    host.shutdown().unwrap();
}

#[test]
fn a_paused_contender_can_make_one_new_call_after_a_full_host_restart() {
    let (f, mut host, runtime, sequence) = settle_with_background_stopped(TaskChange::Pause);
    assert_eq!(runtime.report(0).unwrap().paused_jobs, 1);
    host.shutdown().unwrap();
    drop(runtime);
    drop(host);
    let (mut host, mut runtime) = f.open();
    control_waiter(
        &mut runtime,
        &mut host,
        sequence,
        1,
        TaskChange::Resume {
            recover_dispatched: false,
        },
    );
    plan_support::until(&mut host, &mut runtime, |r| {
        r.report(0).unwrap().ready_for_review == 12
    });
    assert_eq!(f.count("shared", "attempts"), 12);
    assert_eq!(physical_order(&f).last().unwrap(), "background");
    let usage = runtime.resource_usages(&host).unwrap();
    assert_eq!(
        usage
            .iter()
            .find(|r| r.kind == "service")
            .unwrap()
            .model_calls,
        12
    );
    let tasks = usage
        .iter()
        .filter(|r| r.kind == "task")
        .collect::<Vec<_>>();
    assert_eq!(tasks.len(), 12);
    assert!(tasks.iter().all(|r| r.model_calls == 1 && r.samples == 1));
    host.shutdown().unwrap();
}

#[test]
fn a_background_waiter_on_a_busy_adapter_does_not_idle_an_independent_lane() {
    let f = Fixture::new();
    gated_peer(&f, "occupied", "gate");
    f.peer("free", "normal", false);
    f.route("holder", "occupied");
    f.route("background", "occupied");
    for index in 0..10 {
        f.route(&format!("interactive-{index}"), "free");
    }
    let mut config = f.read("runtime.json");
    config["max_jobs_per_tick"] = json!(1);
    config["max_concurrent_reasoning"] = json!(2);
    for route in config["routes"].as_array_mut().unwrap() {
        if route["id"] == "holder" {
            route["budget"]["max_runtime_ms"] = json!(GATE_TIMEOUT_MS);
        } else {
            route["activation"] = json!({"kind":"at_time","unix_ms":2000});
        }
        if route["reasoner"]["adapter_id"] == "free" {
            route["priority"] = json!(3);
        }
    }
    f.write("runtime.json", config);
    let (mut host, mut runtime) = f.open();
    host.poll_inputs().unwrap();
    runtime.tick_at(&mut host, 1000).unwrap();
    wait_for_marker(&f, "occupied.started");
    // Run past a full high-priority quota while neither the holder nor its
    // same-adapter waiter can make progress on this lane.
    let deadline = Instant::now() + Duration::from_secs(30);
    while runtime.report(0).unwrap().ready_for_review < 10 {
        let tick = runtime.tick_at(&mut host, 2000).unwrap();
        assert!(tick.failed.is_empty(), "{:?}", tick.failed);
        assert!(
            Instant::now() < deadline,
            "independent solver stopped progressing"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(f.count("free", "attempts"), 10);
    assert_eq!(f.count("occupied", "attempts"), 1);
    f.release("occupied");
    plan_support::until(&mut host, &mut runtime, |r| {
        r.report(0).unwrap().ready_for_review == 12
    });
    assert_eq!(f.count("occupied", "attempts"), 2);
    host.shutdown().unwrap();
}

fn binary_contention_fixture() -> Fixture {
    let f = Fixture::new();
    gated_peer(&f, "disk-hog", "gate");
    f.peer("frame", "normal", false);
    gated_peer(&f, "shared", "gate_each");
    let candidate = "arcs.solution_candidate.nearest.v1";
    let frame_schema = "arcs.task.frame.v1";
    let observe = json!({"adapter_id":"frame","capability_id":"frame.observe"});
    let action = json!({"adapter_id":"frame","capability_id":"record"});
    let assess = json!({"adapter_id":"frame","capability_id":"assess"});
    let mut profile = f.read("frame.json");
    profile["frame_source"] = json!(true);
    profile["extra_capabilities"] = json!([
        {"id":"frame.observe","contract":{"kind":"observe","emits":[frame_schema]},"required_permissions":["observe.read"]},
        {"id":"record","contract":{"kind":"act","accepts":[candidate],"emits":[candidate],"idempotent":true},"required_permissions":["test.record"]},
        {"id":"assess","contract":{"kind":"reason","emits":["arcs.goal_assessment_candidate.v1"]},"required_permissions":["reason.compute"]}
    ]);
    f.write("frame.json", profile);
    let mut grant = f.read("frame-grant.json");
    grant["producer_class"] = json!("adapter");
    grant["reasoning_limits_v2"]["methods"] = json!(["rules"]);
    grant["reasoning_limits_v2"]["resources"]["max_iterations"] = json!(32);
    grant["enabled_capabilities"] =
        json!(["solution.propose", "frame.observe", "record", "assess"]);
    grant["granted_permissions"] =
        json!(["reason.compute", "observe.read", "test.record", "data.read"]);
    grant["ingress_source_kind"] = json!("sensor");
    grant["data_limits"] = json!({"max_object_bytes":16,"max_chunk_bytes":16});
    grant["reasoning_limits_v2"]["resources"]["max_context_items"] = json!(8);
    f.write("frame-grant.json", grant);
    let mut grant = f.read("shared-grant.json");
    grant["granted_permissions"] = json!(["reason.compute", "data.receive"]);
    grant["input_data_limits"] = json!({"max_total_bytes":16,"max_objects":1});
    f.write("shared-grant.json", grant);
    let mut shared_profile = f.read("shared.json");
    shared_profile["signal_reply"] = json!(true);
    f.write("shared.json", shared_profile);
    f.write(
        "frame-schema.json",
        json!({"$id":frame_schema,"type":"object","required":["frame"],"properties":{"frame":{"type":"object"}},"additionalProperties":false}));
    let mut host_config = f.read("host.json");
    host_config["schemas"]
        .as_array_mut()
        .unwrap()
        .push(json!("frame-schema.json"));
    host_config["resource_pools"] = json!({"frame_io":1});
    for adapter in host_config["adapters"].as_array_mut().unwrap() {
        if adapter["grant_file"] == "disk-hog-grant.json"
            || adapter["grant_file"] == "frame-grant.json"
        {
            adapter["reasoning_resources"] = json!({"frame_io":1});
        }
    }
    f.write("host.json", host_config);
    f.route("hog", "disk-hog");
    f.route("binary-background", "shared");
    f.route("holder", "shared");
    f.route("background", "shared");
    for index in 0..10 {
        f.route(&format!("interactive-{index}"), "shared");
    }
    let mut cfg = f.read("runtime.json");
    cfg["max_jobs_per_tick"] = json!(1);
    cfg["max_concurrent_reasoning"] = json!(2);
    let routes = cfg["routes"].as_array_mut().unwrap();
    routes[1]["budget"]["max_context_items"] = json!(4);
    routes[1]["allowed_capabilities"] = json!([action]);
    let mut assessment_budget = routes[1]["budget"].clone();
    assessment_budget["max_context_items"] = json!(8);
    assessment_budget["max_iterations"] = json!(32);
    routes[1]["goal"] = json!({
        "max_rounds": 1,"max_wait_ticks":500,
        "sources":[{"id":"frame","capability":observe,"schema_id":frame_schema,"payload_fields":["frame"],
            "binary":{"name":"sample","source":observe,"reference_pointer":"/frame"}}],
        "actions":[{"capability":action,"verification_schema_id":candidate}],"approval":{"mode":"manual"},
        "assessment":{"capability":assess,"method":"rules","objective":"assess test evidence","constraints":{},"budget":assessment_budget},
        "execution_payload_fields":["value"]
    });
    for route in routes {
        route["objective"] = route["id"].clone();
        route["budget"]["max_runtime_ms"] = json!(GATE_TIMEOUT_MS);
        if route["id"] != "hog" && route["id"] != "binary-background" {
            let start = if route["id"] == "holder" { 1500 } else { 2000 };
            route["activation"] = json!({"kind":"at_time","unix_ms":start});
            if route["id"] != "background" {
                route["priority"] = json!(3);
            }
        }
    }
    f.write("runtime.json", cfg);
    f
}

#[test]
fn a_blocked_binary_source_does_not_hide_another_waiter_for_the_same_solver_and_priority() {
    let f = binary_contention_fixture();
    let (mut host, mut runtime) = f.open();
    host.poll_inputs().unwrap();
    let journal = rusqlite::Connection::open(f.directory.join("runtime.sqlite")).unwrap();
    let deadline = Instant::now() + Duration::from_secs(150);
    loop {
        let tick = runtime.tick_at(&mut host, 1000).unwrap();
        assert!(tick.failed.is_empty(), "{:?}", tick.failed);
        let bound: bool = journal.query_row(
            "SELECT EXISTS(SELECT 1 FROM runtime_reasoning_requests r JOIN runtime_jobs j ON j.sequence=r.sequence WHERE j.route_id='binary-background' AND r.abandoned=0)",
            [], |row| row.get(0)
        ).unwrap();
        if bound {
            assert_eq!(host.resource_usage()[0].used, 1);
            break;
        }
        assert!(
            Instant::now() < deadline,
            "binary planner did not reach the contested resource: {:?}",
            runtime.report(0).unwrap()
        );
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(f.count("disk-hog", "attempts"), 1);
    while !f.directory.join("shared.1.started").exists() {
        let tick = runtime.tick_at(&mut host, 1500).unwrap();
        assert!(tick.failed.is_empty(), "{:?}", tick.failed);
        assert!(
            Instant::now() < deadline,
            "holder did not reach the shared solver"
        );
    }
    assert_eq!(physical_order(&f), ["holder"]);
    // The plain P0 is admitted after the holder. Observe its actual request
    // on the occupied solver before releasing the first physical call.
    loop {
        let tick = runtime.tick_at(&mut host, 2000).unwrap();
        assert!(tick.failed.is_empty(), "{:?}", tick.failed);
        if journal
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM runtime_reasoning_requests r
             JOIN runtime_jobs j ON j.sequence=r.sequence
             WHERE j.route_id='background' AND r.abandoned=0)",
                [],
                |row| row.get::<_, bool>(0),
            )
            .unwrap()
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "plain P0 never tried the shared solver"
        );
    }
    for ordinal in 1..=9 {
        if physical_order(&f).last().unwrap() == "background" {
            break;
        }
        // Both admitted P0 jobs get ordinary retries while the shared worker is
        // live. Only the plain request can use the next physically free slot.
        tick_while_occupied(&mut host, &mut runtime, &f, ordinal);
        tick_while_occupied(&mut host, &mut runtime, &f, ordinal);
        f.release(&format!("shared.{ordinal}"));
        wait_for_marker(&f, &format!("shared.{ordinal}.emitted"));
        wait_for_next_call(&f, &mut host, &mut runtime, ordinal + 1);
    }
    let order = physical_order(&f);
    assert!(!order.iter().any(|r| r == "binary-background"));
    for ordinal in 1..=13 {
        f.release(&format!("shared.{ordinal}"));
    }
    f.release("disk-hog");
    assert!(
        order.iter().any(|r| r == "background"),
        "eligible P0 did not reach shared solver: {order:?}"
    );
    while !physical_order(&f).iter().any(|r| r == "binary-background") {
        let tick = runtime.tick_at(&mut host, 2000).unwrap();
        assert!(tick.failed.is_empty(), "{:?}", tick.failed);
        assert!(
            Instant::now() < deadline,
            "binary job did not dispatch after its source was released"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
    let db = rusqlite::Connection::open(f.directory.join("shared.sqlite")).unwrap();
    let transferred: String = db
        .query_row(
            "SELECT json_extract(input,'$.input_data[0].reference.id')
         FROM results WHERE json_extract(input,'$.objective')='binary-background'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(transferred, "sample");
    host.shutdown().unwrap();
}
