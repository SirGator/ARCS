#[path = "support/parallel.rs"]
mod parallel_support;
#[path = "support/plans.rs"]
mod plan_support;
mod support;

use arcs_host::task_runtime::{
    TaskRuntime,
    queue::{TaskQueueQuery, TaskQueueScope},
};
use serde_json::{Value, json};

fn page(runtime: &TaskRuntime, after: u64, limit: usize) -> Value {
    let report = runtime
        .task_queue(TaskQueueQuery {
            scope: TaskQueueScope::All,
            after_sequence: after,
            through_sequence: None,
            limit,
        })
        .unwrap();
    serde_json::to_value(report).unwrap()
}

#[test]
fn the_queue_keeps_unresolved_charges_after_restart_and_omits_unspecified_limits() {
    let f = parallel_support::Fixture::new();
    for (route, mode) in [
        ("failed", "fail"),
        ("plain", "normal"),
        ("denied", "normal"),
    ] {
        f.peer(route, mode, false);
        f.route(route, route);
    }
    let mut grant = f.read("failed-grant.json");
    grant["reasoning_limits_v2"]["resources"]["max_output_tokens"] = json!(16);
    f.write("failed-grant.json", grant);
    let mut config = f.read("runtime.json");
    config["routes"][0]["budget"]["max_output_tokens"] = json!(16);
    config["routes"][0]["task_budget"] = json!({
        "max_model_calls":3, "max_tokens":40, "max_wall_clock_ms":12000
    });
    config["routes"][2]["task_budget"] = json!({"max_wall_clock_ms":19});
    f.write("runtime.json", config);

    let (mut host, mut runtime) = f.open();
    plan_support::until(&mut host, &mut runtime, |r| {
        let report = r.report(0).unwrap();
        report.ready_for_review == 1
            && report.failed_jobs > 0
            && page(r, 0, 3)["tasks"]
                .as_array()
                .unwrap()
                .iter()
                .any(|t| t["state"] == "budget_exhausted")
    });
    let tasks = page(&runtime, 0, 3)["tasks"].as_array().unwrap().clone();
    assert_eq!(tasks.len(), 3);
    for task in &tasks {
        match task["route_id"].as_str().unwrap() {
            "failed" => assert_eq!(
                task["task_budget"],
                json!({
                    "task_sequence":task["sequence"],
                    "model_calls":{"limit":3, "charged":1},
                    "output_tokens":{"limit":40, "charged":16},
                    "wall_clock_ms":{"limit":12000, "charged":10000}
                })
            ),
            "plain" => assert!(task.get("task_budget").is_none()),
            "denied" => assert_eq!(
                task["task_budget"],
                json!({
                    "task_sequence":task["sequence"],
                    "wall_clock_ms":{"limit":19, "charged":0}
                })
            ),
            _ => panic!("unexpected task"),
        }
    }
    assert_eq!(f.count("failed", "attempts"), 1);
    assert_eq!(f.count("denied", "attempts"), 0);
    host.shutdown().unwrap();
    drop((runtime, host));

    let (mut host, runtime) = f.open();
    for task in tasks {
        let sequence = task["sequence"].as_u64().unwrap();
        assert_eq!(page(&runtime, sequence - 1, 1)["tasks"][0], task);
    }
    host.shutdown().unwrap();
}

#[test]
fn generated_steps_report_only_their_own_template_limit_and_reservations() {
    let f = plan_support::fixture("normal", "normal");
    let mut config = f.read("runtime.json");
    config["routes"][0]["task_budget"] = json!({"max_model_calls":5});
    config["routes"][0]["plan"]["templates"][0]["route"]["task_budget"] =
        json!({"max_model_calls":2});
    f.write("runtime.json", config);
    let (mut host, mut runtime) = f.open();
    plan_support::until(&mut host, &mut runtime, |r| {
        r.report(0).unwrap().ready_for_review == 4
    });
    let plan = runtime.plans_after(0, 1).unwrap().remove(0);
    for task in page(&runtime, 0, 4)["tasks"].as_array().unwrap() {
        let sequence = task["sequence"].as_u64().unwrap();
        let limit = if sequence == plan.sequence {
            Some(5)
        } else {
            let step = plan
                .steps
                .iter()
                .find(|step| step.sequence == sequence)
                .unwrap();
            (step.template_id == "a").then_some(2)
        };
        if let Some(limit) = limit {
            assert_eq!(
                task["task_budget"],
                json!({
                    "task_sequence":sequence, "model_calls":{"limit":limit, "charged":1}
                })
            );
        } else {
            assert!(task.get("task_budget").is_none());
        }
    }
    host.shutdown().unwrap();
}

#[test]
fn each_recurrence_reports_its_own_settled_charges() {
    let f = parallel_support::Fixture::new();
    f.peer("nearest", "normal", false);
    f.route("periodic", "nearest");
    let mut config = f.read("runtime.json");
    config["routes"][0]["recurrence"] = json!({"every_ms":1000,"max_occurrences":2});
    config["routes"][0]["task_budget"] = json!({"max_model_calls":1, "max_wall_clock_ms":14000});
    f.write("runtime.json", config);

    let (mut host, mut runtime) = f.open();
    for (time, count) in [(1000, 1), (2000, 2)] {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while runtime.report(0).unwrap().ready_for_review != count {
            let tick = runtime.tick_at(&mut host, time).unwrap();
            assert!(tick.failed.is_empty());
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(3));
        }
    }
    let usages = runtime.resource_usages(&host).unwrap();
    let tasks = page(&runtime, 0, 2);
    assert!(
        tasks["tasks"][1]["route_id"]
            .as_str()
            .unwrap()
            .starts_with("check:")
    );
    for task in tasks["tasks"].as_array().unwrap() {
        let sequence = task["sequence"].as_u64().unwrap();
        let usage = usages
            .iter()
            .find(|r| r.kind == "task" && r.id == sequence.to_string())
            .unwrap();
        assert_eq!(
            task["task_budget"],
            json!({
                "task_sequence":sequence,
                "model_calls":{"limit":1,"charged":1},
                "wall_clock_ms":{"limit":14000,"charged":usage.wall_clock_ms}
            })
        );
    }
    host.shutdown().unwrap();
}

#[test]
fn legacy_journal_rows_without_a_task_budget_keep_their_queue_shape() {
    let f = parallel_support::Fixture::new();
    f.peer("nearest", "normal", false);
    f.route("plain", "nearest");
    let (mut host, mut runtime) = f.open();
    plan_support::until(&mut host, &mut runtime, |r| {
        r.report(0).unwrap().ready_for_review == 1
    });
    let original = page(&runtime, 0, 1);
    assert!(original["tasks"][0].get("task_budget").is_none());
    host.shutdown().unwrap();
    drop((runtime, host));
    rusqlite::Connection::open(f.directory.join("runtime.sqlite"))
        .unwrap()
        .execute("DROP TABLE runtime_task_budget_reservations", [])
        .unwrap();
    let (mut host, runtime) = f.open();
    assert_eq!(page(&runtime, 0, 1), original);
    host.shutdown().unwrap();
}
