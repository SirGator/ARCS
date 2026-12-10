#[path = "support/parallel.rs"]
mod parallel_support;
#[path = "task_priorities/physical_admissions.rs"]
mod physical_admissions;
#[path = "support/plans.rs"]
mod plan_support;
mod support;

use arcs_host::{
    Host,
    task_runtime::{RuntimeConfig, TaskRuntime},
};
use parallel_support::Fixture;
use serde_json::json;
use std::time::{Duration, Instant};

fn reopen(f: &Fixture, host: &Host) -> TaskRuntime {
    TaskRuntime::open(
        host,
        RuntimeConfig::load(f.directory.join("runtime.json")).unwrap(),
    )
    .unwrap()
}

fn gated() -> Fixture {
    let f = Fixture::new();
    for name in ["a", "b"] {
        f.peer(name, "gate", false);
        f.route(name, name);
    }
    let mut config = f.read("runtime.json");
    config["max_jobs_per_tick"] = json!(1);
    f.write("runtime.json", config);
    f
}

#[test]
fn single_step_restarts_preserve_both_weights_and_low_priority_progress() {
    let f = gated();
    let mut config = f.read("runtime.json");
    config["routes"][0]["priority"] = json!(3);
    f.write("runtime.json", config);
    let (mut host, mut runtime) = f.open();
    host.poll_inputs().unwrap();
    for _ in 0..18 {
        let tick = runtime.tick(&mut host).unwrap();
        assert!(tick.failed.is_empty());
        drop(runtime);
        runtime = reopen(&f, &host);
    }
    let dispatch = runtime.report(0).unwrap().dispatch;
    // Classes 1 and 2 are empty: class 3 receives eight turns, class 0 one.
    assert_eq!(dispatch.classes[3].selections, 16);
    assert_eq!(dispatch.classes[0].selections, 2);
    assert_eq!(dispatch.classes[0].last_sequence, 2);
    assert_eq!(dispatch.classes[3].last_sequence, 1);
    host.shutdown().unwrap();
}

#[test]
fn default_priority_round_robin_survives_a_host_and_runtime_restart() {
    let f = gated();
    let (mut host, mut runtime) = f.open();
    host.poll_inputs().unwrap();
    runtime.tick(&mut host).unwrap();
    assert_eq!(
        runtime.report(0).unwrap().dispatch.classes[0].last_sequence,
        1
    );
    host.shutdown().unwrap();
    drop(runtime);
    drop(host);
    let (mut host, mut runtime) = f.open();
    runtime.tick(&mut host).unwrap();
    let class = &runtime.report(0).unwrap().dispatch.classes[0];
    assert_eq!(class.last_sequence, 2);
    assert_eq!(class.selections, 2);
    host.shutdown().unwrap();
}

#[test]
fn generated_steps_use_operator_template_priorities_and_migrate_without_new_artifacts() {
    let f = plan_support::fixture("gate", "gate");
    let mut config = f.read("runtime.json");
    config["routes"][0]["plan"]["templates"][0]["route"]["priority"] = json!(3);
    config["routes"][0]["plan"]["templates"][1]["route"]["priority"] = json!(1);
    config["max_jobs_per_tick"] = json!(1);
    f.write("runtime.json", config);
    let (mut host, mut runtime) = f.open();
    plan_support::until(&mut host, &mut runtime, |r| {
        !r.plans_after(0, 1).unwrap().is_empty()
    });
    let receipt = runtime.plans_after(0, 1).unwrap().remove(0);
    let core_count = host.report().unwrap().stored_artifacts;
    drop(runtime);
    let connection = rusqlite::Connection::open(f.directory.join("runtime.sqlite")).unwrap();
    connection.execute_batch("DROP TABLE runtime_job_priorities; DROP TABLE runtime_dispatch_state; DROP TABLE runtime_dispatch_classes;").unwrap();
    let runtime = reopen(&f, &host);
    for step in receipt.steps {
        let actual: u8 = connection
            .query_row(
                "SELECT priority FROM runtime_job_priorities WHERE sequence=?1",
                [step.sequence as i64],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            actual,
            match step.template_id.as_str() {
                "a" => 3,
                "b" => 1,
                _ => 0,
            }
        );
    }
    assert_eq!(host.report().unwrap().stored_artifacts, core_count);
    assert!(
        runtime
            .report(0)
            .unwrap()
            .dispatch
            .classes
            .iter()
            .all(|c| c.selections == 0)
    );
    host.shutdown().unwrap();
}

#[test]
fn invalid_priorities_are_rejected_and_default_zero_keeps_existing_identity() {
    let f = gated();
    let (mut host, runtime) = f.open();
    drop(runtime);
    let count = host.report().unwrap().stored_artifacts;
    let mut config = f.read("runtime.json");
    config["routes"][0]["priority"] = json!(0);
    f.write("runtime.json", config.clone());
    drop(reopen(&f, &host));
    assert_eq!(host.report().unwrap().stored_artifacts, count);
    config["routes"][0]["priority"] = json!(4);
    f.write("runtime.json", config.clone());
    assert!(
        TaskRuntime::open(
            &host,
            RuntimeConfig::load(f.directory.join("runtime.json")).unwrap()
        )
        .is_err()
    );
    config["routes"][0]["priority"] = json!(3);
    f.write("runtime.json", config);
    // An established route cannot gain priority through a changed configuration.
    assert!(
        TaskRuntime::open(
            &host,
            RuntimeConfig::load(f.directory.join("runtime.json")).unwrap()
        )
        .is_err()
    );
    host.shutdown().unwrap();
}

#[test]
fn model_proposals_cannot_assign_their_own_step_priority() {
    let f = plan_support::fixture("normal", "normal");
    let mut model = f.read("planner.json");
    model["proposal"]["steps"][0]["priority"] = json!(3);
    f.write("planner.json", model);
    let (mut host, mut runtime) = f.open();
    plan_support::until(&mut host, &mut runtime, |r| {
        r.report(0).unwrap().failed_jobs == 1
    });
    // The closed candidate schema rejects this even before plan compilation.
    assert!(runtime.plans_after(0, 1).unwrap().is_empty());
    assert!(plan_support::artifacts(&host, "arcs.plan.v1").is_empty());
    assert!(!f.started("a") && !f.started("b"));
    plan_support::assert_no_authority(&host);
    host.shutdown().unwrap();
}

#[test]
fn interactive_work_can_use_a_finished_workers_slot_before_the_background_cohort_rotates() {
    check_interactive_dispatch_after_worker_reply(false);
}

#[test]
fn interactive_work_can_use_a_finished_workers_pool_claim_before_the_background_cohort_rotates() {
    check_interactive_dispatch_after_worker_reply(true);
}

fn check_interactive_dispatch_after_worker_reply(shared_pool: bool) {
    let f = Fixture::new();
    f.peer("bulk", "gate", false);
    f.peer("interactive", "normal", false);
    for index in 0..8 {
        f.route(&format!("background-{index}"), "bulk");
    }
    f.route("interactive", "interactive");
    let mut config = f.read("runtime.json");
    for route in config["routes"].as_array_mut().unwrap() {
        route["task_budget"] = json!({"max_model_calls":1});
    }
    let interactive = config["routes"].as_array_mut().unwrap().last_mut().unwrap();
    interactive["priority"] = json!(3);
    interactive["activation"] = json!({"kind":"at_time","unix_ms":2000});
    config["max_jobs_per_tick"] = json!(1);
    config["max_concurrent_reasoning"] = json!(if shared_pool { 2 } else { 1 });
    f.write("runtime.json", config);

    if shared_pool {
        let mut host = f.read("host.json");
        host["resource_pools"] = json!({"gpu":1});
        for adapter in host["adapters"].as_array_mut().unwrap() {
            if matches!(
                adapter["grant_file"].as_str(),
                Some("bulk-grant.json" | "interactive-grant.json")
            ) {
                adapter["reasoning_resources"] = json!({"gpu":1});
            }
        }
        f.write("host.json", host);
    }

    let mut profile = f.read("bulk.json");
    profile["signal_reply"] = json!(true);
    f.write("bulk.json", profile);
    let (mut host, mut runtime) = f.open();
    host.poll_inputs().unwrap();
    runtime.tick_at(&mut host, 1000).unwrap();
    wait_for_marker(&f, "bulk.started");

    // The live call retains its slot or shared pool claim while the interactive task is ready.
    for _ in 0..3 {
        runtime.tick_at(&mut host, 2000).unwrap();
    }
    assert_eq!(f.count("interactive", "attempts"), 0);
    if shared_pool {
        assert_eq!(host.resource_usage()[0].used, 1);
    }
    f.release("bulk");
    wait_for_marker(&f, "bulk.emitted");
    let before = runtime.report(0).unwrap().dispatch;
    // At most one background slot can precede the next high-priority slot in the wheel.
    // Allow several ticks for the process pipe, without rotating the eight background tasks.
    for _ in 0..8 {
        runtime.tick_at(&mut host, 2000).unwrap();
        std::thread::sleep(Duration::from_millis(10));
        if f.started("interactive") {
            break;
        }
    }
    let after = runtime.report(0).unwrap().dispatch;
    assert!(
        f.started("interactive"),
        "no interactive call after {} high and {} background selections",
        after.classes[3].selections - before.classes[3].selections,
        after.classes[0].selections - before.classes[0].selections
    );
    let deadline = Instant::now() + Duration::from_secs(30);
    while runtime.report(0).unwrap().ready_for_review < 9 {
        let tick = runtime.tick_at(&mut host, 2000).unwrap();
        assert!(tick.failed.is_empty(), "{:?}", tick.failed);
        assert!(Instant::now() < deadline, "tasks did not finish");
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(f.count("bulk", "attempts"), 8);
    assert_eq!(f.count("interactive", "attempts"), 1);
    if shared_pool {
        assert_eq!(host.resource_usage()[0].used, 0);
    }
    host.shutdown().unwrap();
}

fn wait_for_marker(f: &Fixture, name: &str) {
    let path = f.directory.join(name);
    let deadline = Instant::now() + Duration::from_secs(30);
    while !path.exists() {
        assert!(Instant::now() < deadline, "missing peer event {name}");
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn a_foreign_waiter_requests_collection_but_only_the_owner_settles_the_finished_call() {
    use arcs_host::task_runtime::queue::{TaskQueueQuery, TaskQueueScope};

    fn charged_time(runtime: &TaskRuntime) -> u64 {
        runtime
            .task_queue(TaskQueueQuery {
                scope: TaskQueueScope::All,
                after_sequence: 0,
                through_sequence: None,
                limit: 1,
            })
            .unwrap()
            .tasks
            .remove(0)
            .task_budget
            .unwrap()
            .wall_clock_ms
            .unwrap()
            .charged
    }

    let f = Fixture::new();
    f.peer("bulk", "gate", false);
    f.peer("interactive", "normal", false);
    let mut profile = f.read("bulk.json");
    profile["signal_reply"] = json!(true);
    f.write("bulk.json", profile);
    f.route("bulk", "bulk");
    f.route("unaffordable", "bulk");
    f.route("interactive", "interactive");
    let mut primary = f.read("runtime.json");
    primary["max_jobs_per_tick"] = json!(1);
    primary["max_concurrent_reasoning"] = json!(1);
    primary["routes"][0]["task_budget"] = json!({"max_wall_clock_ms":10000,"max_model_calls":1});
    primary["routes"][1]["task_budget"] = json!({"max_wall_clock_ms":1});
    let mut foreign_route = primary["routes"].as_array_mut().unwrap().pop().unwrap();
    foreign_route["task_budget"] = primary["routes"][0]["task_budget"].clone();
    let mut secondary = primary.clone();
    secondary["runtime_id"] = json!("foreign-waiter");
    secondary["journal"] = json!("foreign.sqlite");
    secondary["routes"] = json!([foreign_route]);
    f.write("runtime.json", primary);
    f.write("foreign.json", secondary);
    let (mut host, mut owner) = f.open();
    let mut waiter = TaskRuntime::open(
        &host,
        RuntimeConfig::load(f.directory.join("foreign.json")).unwrap(),
    )
    .unwrap();

    host.poll_inputs().unwrap();
    owner.tick_at(&mut host, 1000).unwrap();
    wait_for_marker(&f, "bulk.started");
    f.release("bulk");
    wait_for_marker(&f, "bulk.emitted");
    for _ in 0..8 {
        waiter.tick_at(&mut host, 1000).unwrap();
        std::thread::sleep(Duration::from_millis(10));
    }
    let schema = "arcs.solution_candidate.nearest.v1";
    assert!(plan_support::artifacts(&host, schema).is_empty());
    assert_eq!(charged_time(&owner), 10000);
    assert_eq!(charged_time(&waiter), 10000);
    assert_eq!(f.count("interactive", "attempts"), 0);

    // The owner's next regular selection is its second task, which cannot afford a call.
    // Only the waiter's earlier request can have triggered collection of the first call here.
    owner.tick_at(&mut host, 1000).unwrap();
    let owner_report = owner.report(0).unwrap();
    assert_eq!(owner_report.dispatch.classes[0].last_sequence, 2);
    assert_eq!(owner_report.ready_for_review, 0);
    assert_eq!(plan_support::artifacts(&host, schema).len(), 1);
    assert!(charged_time(&owner) < 10000);
    assert_eq!(charged_time(&waiter), 10000);
    waiter.tick_at(&mut host, 1000).unwrap();
    wait_for_marker(&f, "interactive.started");
    plan_support::until(&mut host, &mut owner, |r| {
        r.report(0).unwrap().ready_for_review == 1
    });
    plan_support::until(&mut host, &mut waiter, |r| {
        r.report(0).unwrap().ready_for_review == 1
    });
    assert_eq!(f.count("bulk", "attempts"), 1);
    assert_eq!(f.count("interactive", "attempts"), 1);
    host.shutdown().unwrap();
}
