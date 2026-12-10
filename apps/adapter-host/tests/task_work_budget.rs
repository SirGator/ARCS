#[path = "support/goals.rs"]
mod goals;
#[path = "support/parallel.rs"]
mod parallel_support;
#[path = "support/plans.rs"]
mod plans;
mod support;

use arcs::approval::ApprovalDecision;
use arcs::core::{Actor, ActorType, SystemClock};
use arcs::runtime::work_context::WorkContextService;
use arcs_host::Host;
use arcs_host::task_runtime::goal::GoalState;
use arcs_host::task_runtime::queue::{TaskQueueQuery, TaskQueueRow, TaskQueueScope};
use arcs_host::task_runtime::{RuntimeConfig, TaskRuntime};
use serde_json::json;
use std::time::{Duration, Instant};

fn queue(runtime: &TaskRuntime) -> Vec<TaskQueueRow> {
    runtime
        .task_queue(TaskQueueQuery {
            scope: TaskQueueScope::All,
            after_sequence: 0,
            through_sequence: None,
            limit: 32,
        })
        .unwrap()
        .tasks
}

fn until(
    host: &mut Host,
    runtime: &mut TaskRuntime,
    now: u64,
    done: impl Fn(&Host, &TaskRuntime) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        runtime.tick_at(host, now).unwrap();
        if done(host, runtime) {
            return;
        }
        assert!(Instant::now() < deadline, "tasks: {:?}", queue(runtime));
        std::thread::sleep(Duration::from_millis(3));
    }
}

#[test]
fn each_task_owns_its_budget_and_unbounded_requests_never_reach_the_peer() {
    let f = parallel_support::Fixture::new();
    f.peer("nearest", "normal", false);
    for id in ["first", "second", "unknown-tokens", "too-slow"] {
        f.route(id, "nearest");
    }
    let mut config = f.read("runtime.json");
    config["routes"][0]["task_budget"] = json!({"max_model_calls":1});
    config["routes"][1]["task_budget"] = json!({"max_model_calls":1});
    config["routes"][2]["task_budget"] = json!({"max_tokens":20});
    config["routes"][3]["task_budget"] = json!({"max_wall_clock_ms":9999});
    f.write("runtime.json", config);
    let (mut host, mut runtime) = f.open();
    until(&mut host, &mut runtime, 1000, |_, r| {
        let tasks = queue(r);
        tasks.len() == 4
            && tasks
                .iter()
                .all(|row| matches!(row.state.as_str(), "ready_for_review" | "budget_exhausted"))
    });
    let contexts = WorkContextService::new(host.store(), host.schemas(), &SystemClock);
    for row in queue(&runtime) {
        let context = contexts
            .current("parallel-test", row.sequence)
            .unwrap()
            .unwrap();
        match row.route_id.as_str() {
            "first" | "second" => {
                assert_eq!(row.state, "ready_for_review");
                assert_eq!(context.budget.max_model_calls, 1);
                assert_eq!(context.budget.max_tokens, 0);
                assert_eq!(context.budget.max_wall_clock_ms, 0);
            }
            "unknown-tokens" => {
                assert_eq!(row.state, "budget_exhausted");
                assert_eq!(context.budget.max_tokens, 20);
            }
            "too-slow" => {
                assert_eq!(row.state, "budget_exhausted");
                assert_eq!(context.budget.max_wall_clock_ms, 9999);
            }
            _ => panic!("unexpected route"),
        }
    }
    assert_eq!(f.count("nearest", "attempts"), 2);
    host.shutdown().unwrap();
}

#[test]
fn failed_calls_keep_their_unmeasured_token_reservation_across_restart() {
    let f = parallel_support::Fixture::new();
    f.peer("primary", "fail", false);
    f.peer("fallback", "normal", false);
    f.route("nearest", "primary");
    for id in ["primary", "fallback"] {
        let file = format!("{id}-grant.json");
        let mut grant = f.read(&file);
        grant["reasoning_limits_v2"]["resources"]["max_output_tokens"] = json!(16);
        f.write(&file, grant);
    }
    let mut config = f.read("runtime.json");
    let route = &mut config["routes"][0];
    route["budget"]["max_output_tokens"] = json!(16);
    route["task_budget"] = json!({"max_tokens":31});
    route["reasoning_recovery"] = json!({
        "alternatives":[{"capability":{"adapter_id":"fallback","capability_id":"solution.propose"},"method":"learned","budget":route["budget"]}],
        "delay_ms":5000
    });
    f.write("runtime.json", config);
    let (mut host, mut runtime) = f.open();
    until(&mut host, &mut runtime, 1000, |h, _| {
        h.store().committed_after(0).unwrap().iter().any(|entry| {
            entry.artifact.schema_id.0 == arcs::reasoning::recovery::STEP_SCHEMA
                && entry.artifact.payload["not_before_unix_ms"].as_u64() == Some(6000)
        })
    });
    assert_eq!(f.count("primary", "attempts"), 1);
    assert_eq!(f.count("fallback", "attempts"), 0);
    host.shutdown().unwrap();
    drop(runtime);
    drop(host);

    let (mut host, mut runtime) = f.open();
    until(&mut host, &mut runtime, 6000, |_, r| {
        queue(r).iter().any(|row| row.state == "budget_exhausted")
    });
    assert_eq!(f.count("primary", "attempts"), 1);
    assert_eq!(f.count("fallback", "attempts"), 0);
    host.shutdown().unwrap();
}

#[test]
fn an_approved_fan_change_requires_capacity_for_its_assessment_after_restart() {
    for limit in [1, 2] {
        let f = goals::Fixture::new();
        f.manual();
        let mut profile = f.read("input-profile.json");
        profile["events"][0]["payload"] =
            json!({"device_id":"fan-01","enabled":true,"minimum_actuations":1});
        f.write("input-profile.json", profile);
        let mut config = f.read("runtime.json");
        // Both calls specify a maximum of 15,000 ms. An admitted second call uses
        // the unused portion of the first call's settled runtime reservation.
        config["routes"][0]["task_budget"] =
            json!({"max_model_calls":limit, "max_wall_clock_ms":29999});
        f.write("runtime.json", config);
        let mut host = f.host();
        let mut runtime = f.runtime(&host);
        until(&mut host, &mut runtime, 1000, |_, r| {
            r.goals_after(0, 1)
                .unwrap()
                .iter()
                .any(|goal| goal.state == GoalState::AwaitingApproval)
        });
        let goal = runtime.goals_after(0, 1).unwrap().remove(0);
        runtime
            .review_goal(
                &host,
                goal.sequence,
                goal.candidate.as_ref().unwrap(),
                ApprovalDecision::Approved,
                Actor {
                    actor_type: ActorType::Human,
                    id: "operator".into(),
                },
                "approve simulated fan change".into(),
            )
            .unwrap();
        host.shutdown().unwrap();
        drop(runtime);
        drop(host);

        let mut host = f.host();
        let mut runtime = f.runtime(&host);
        until(&mut host, &mut runtime, 2000, |_, r| {
            r.goals_after(0, 1)
                .unwrap()
                .iter()
                .any(|goal| goal.state.terminal())
        });
        let goal = runtime.goals_after(0, 1).unwrap().remove(0);
        let count: i64 = f
            .db("fan")
            .query_row("SELECT actuation_count FROM fan_state", [], |row| {
                row.get(0)
            })
            .unwrap();
        if limit == 1 {
            assert_eq!(goal.state, GoalState::BudgetExhausted);
            assert_eq!(count, 0);
        } else {
            assert_eq!(goal.state, GoalState::Completed);
            assert_eq!(count, 1);
            assert!(goal.assessment.is_some());
        }
        host.shutdown().unwrap();
    }
}

#[test]
fn a_positive_cost_limit_requires_a_supported_cost_source() {
    let f = parallel_support::Fixture::new();
    f.peer("nearest", "normal", false);
    f.route("task", "nearest");
    let mut config = f.read("runtime.json");
    config["routes"][0]["task_budget"] = json!({"max_cost_micros":1});
    f.write("runtime.json", config);
    let mut host = Host::open(f.directory.join("host.json")).unwrap();
    let result = RuntimeConfig::load(f.directory.join("runtime.json"))
        .and_then(|config| TaskRuntime::open(&host, config));
    let Err(error) = result else {
        panic!("host admitted a cost budget without a price source");
    };
    assert!(error.to_string().contains("max_cost_micros"), "{error}");
    assert_eq!(f.count("nearest", "attempts"), 0);
    host.shutdown().unwrap();
}

#[test]
fn restarted_dispatch_needs_capacity_while_a_stored_result_can_be_replayed() {
    let f = parallel_support::Fixture::new();
    for (peer, mode) in [
        ("interrupted", "gate"),
        ("retry", "gate"),
        ("finished", "normal"),
    ] {
        f.peer(peer, mode, false);
        f.route(peer, peer);
    }
    let mut config = f.read("runtime.json");
    config["max_concurrent_reasoning"] = json!(3);
    for route in config["routes"].as_array_mut().unwrap() {
        let calls = if route["id"] == "retry" { 2 } else { 1 };
        route["task_budget"] = json!({"max_model_calls":calls});
    }
    f.write("runtime.json", config);

    let (mut host, mut runtime) = f.open();
    until(&mut host, &mut runtime, 1000, |_, r| {
        f.started("interrupted") && f.started("retry") && r.report(0).unwrap().ready_for_review == 1
    });
    host.shutdown().unwrap();
    drop(runtime);
    drop(host);
    // The finished peer's Core result exists. Recreate a lost runtime completion checkpoint.
    let journal = rusqlite::Connection::open(f.directory.join("runtime.sqlite")).unwrap();
    assert_eq!(journal.execute("UPDATE runtime_jobs SET state='running',result_json=NULL WHERE route_id='finished'", []).unwrap(), 1);
    drop(journal);
    f.release("interrupted");
    f.release("retry");

    let (mut host, mut runtime) = f.open();
    until(&mut host, &mut runtime, 2000, |_, r| {
        queue(r)
            .iter()
            .all(|row| matches!(row.state.as_str(), "budget_exhausted" | "ready_for_review"))
    });
    for row in queue(&runtime) {
        let expected = if row.route_id == "interrupted" {
            "budget_exhausted"
        } else {
            "ready_for_review"
        };
        assert_eq!(row.state, expected, "{}", row.route_id);
    }
    assert_eq!(f.count("interrupted", "attempts"), 1);
    assert_eq!(f.count("retry", "attempts"), 2);
    assert_eq!(f.count("finished", "attempts"), 1);
    host.shutdown().unwrap();
}

#[test]
fn template_steps_each_receive_their_own_budget_under_the_shared_plan_limit() {
    use arcs_host::task_runtime::planning::PlanState;

    let f = plans::fixture("normal", "normal");
    let mut config = f.read("runtime.json");
    let root = &mut config["routes"][0];
    root["task_budget"] = json!({"max_model_calls":1});
    root["max_reasoning_requests"] = json!(4);
    for template in root["plan"]["templates"].as_array_mut().unwrap() {
        template["route"]["task_budget"] = json!({"max_model_calls":1});
    }
    f.write("runtime.json", config);
    let (mut host, mut runtime) = f.open();
    plans::until(&mut host, &mut runtime, |r| {
        r.plans_after(0, 1)
            .unwrap()
            .iter()
            .any(|plan| plan.state == PlanState::ReadyForReview)
    });
    let contexts = WorkContextService::new(host.store(), host.schemas(), &SystemClock);
    let tasks = queue(&runtime);
    assert_eq!(tasks.len(), 4);
    for row in tasks {
        let context = contexts
            .current("parallel-test", row.sequence)
            .unwrap()
            .unwrap();
        assert_eq!(context.budget.max_model_calls, 1);
    }
    for adapter in ["a", "b", "join"] {
        assert_eq!(f.count(adapter, "attempts"), 1);
    }
    host.shutdown().unwrap();
}

#[test]
fn restart_settles_original_latency_only_when_the_terminal_invocation_binds_the_attempt() {
    for legacy_without_attempt in [false, true] {
        let f = parallel_support::Fixture::new();
        f.peer("nearest", "normal", false);
        f.route("task", "nearest");
        let mut config = f.read("runtime.json");
        config["routes"][0]["task_budget"] = json!({"max_wall_clock_ms":10000,"max_model_calls":1});
        f.write("runtime.json", config);
        let (mut host, mut runtime) = f.open();
        let journal = rusqlite::Connection::open(f.directory.join("runtime.sqlite")).unwrap();
        journal.execute_batch(
            "CREATE TRIGGER interrupt_settlement BEFORE UPDATE OF time_charge ON runtime_task_budget_reservations
             BEGIN SELECT RAISE(ABORT, 'stop after Core result, before settlement'); END;"
        ).unwrap();
        support::wait_for_interrupted_checkpoint(|| runtime.tick(&mut host));
        let charged = || -> i64 {
            journal
                .query_row(
                    "SELECT time_charge FROM runtime_task_budget_reservations",
                    [],
                    |row| row.get(0),
                )
                .unwrap()
        };
        assert_eq!(charged(), 10000);
        assert_eq!(f.count("nearest", "attempts"), 1);
        let attempts = plans::artifacts(&host, arcs::reasoning::attempts::SCHEMA);
        assert_eq!(attempts.len(), 1);
        let attempt = &attempts[0];
        let latency = attempt.payload["host_completion_latency_ms"]
            .as_i64()
            .unwrap();
        assert!(latency < 10000);
        let terminal = plans::artifacts(&host, "arcs.invocation.v1")
            .into_iter()
            .find(|artifact| {
                artifact.payload["invocation_id"] == attempt.payload["invocation_id"]
                    && artifact.payload["status"] == "succeeded"
            })
            .unwrap();
        assert_eq!(
            terminal.payload["result_version"],
            attempt.payload["outcome"]["result_version_id"]
        );
        assert_eq!(
            terminal.provenance.unwrap().parents,
            [
                attempt.payload["request_version_id"].as_str().unwrap(),
                attempt.version_id.0.as_str(),
            ]
        );

        host.shutdown().unwrap();
        drop(runtime);
        drop(host);
        journal
            .execute_batch("DROP TRIGGER interrupt_settlement")
            .unwrap();
        if legacy_without_attempt {
            // succeed_with_event stored the request as the sole parent. An unrelated
            // attempt in history must never supply a duration for that older format.
            let core = rusqlite::Connection::open(f.directory.join("core.sqlite")).unwrap();
            assert_eq!(core.execute(
                "UPDATE artifact_versions SET artifact_json=json_remove(artifact_json,'$.provenance.parents[1]') WHERE version_id=?1",
                [&terminal.version_id.0],
            ).unwrap(), 1);
            assert_eq!(core.execute(
                "DELETE FROM artifact_relations WHERE from_version_id=?1 AND to_version_id=?2 AND relation_kind='based_on'",
                [&terminal.version_id.0, &attempt.version_id.0],
            ).unwrap(), 1);
        }

        let (mut host, mut runtime) = f.open();
        until(&mut host, &mut runtime, 2000, |_, r| {
            r.report(0).unwrap().ready_for_review == 1
        });
        assert_eq!(f.count("nearest", "attempts"), 1);
        assert_eq!(
            charged(),
            if legacy_without_attempt {
                10000
            } else {
                latency
            }
        );
        host.shutdown().unwrap();
    }
}

#[test]
fn legacy_reservations_keep_their_attempt_order_through_upgrade_and_replay() {
    let f = parallel_support::Fixture::new();
    f.peer("nearest", "gate", false);
    for route in ["immediate", "later"] {
        f.route(route, "nearest");
    }
    let peer = f.directory.join("peer.py");
    let source = std::fs::read_to_string(&peer).unwrap();
    std::fs::write(
        &peer,
        source.replace("'output_tokens':None", "'output_tokens':3"),
    )
    .unwrap();
    let mut grant = f.read("nearest-grant.json");
    grant["reasoning_limits_v2"]["resources"]["max_output_tokens"] = json!(8);
    f.write("nearest-grant.json", grant);
    let mut config = f.read("runtime.json");
    for route in config["routes"].as_array_mut().unwrap() {
        route["budget"]["max_output_tokens"] = json!(8);
        route["task_budget"] =
            json!({"max_model_calls":2,"max_tokens":16,"max_wall_clock_ms":20000});
    }
    config["routes"][1]["activation"] = json!({"kind":"at_time","unix_ms":5000});
    f.write("runtime.json", config);

    // Interrupt the first physical call. The same request will reserve a second attempt.
    let (mut host, mut runtime) = f.open();
    until(&mut host, &mut runtime, 1000, |_, _| f.started("nearest"));
    host.shutdown().unwrap();
    drop(runtime);
    drop(host);
    f.release("nearest");

    let (mut host, mut runtime) = f.open();
    let journal = rusqlite::Connection::open(f.directory.join("runtime.sqlite")).unwrap();
    journal.execute_batch(
        "CREATE TRIGGER interrupt_settlement BEFORE UPDATE OF time_charge ON runtime_task_budget_reservations
         BEGIN SELECT RAISE(ABORT, 'stop after retried call'); END;"
    ).unwrap();
    support::wait_for_interrupted_checkpoint(|| runtime.tick_at(&mut host, 1000));
    assert_eq!(f.count("nearest", "attempts"), 2);
    let attempts = plans::artifacts(&host, arcs::reasoning::attempts::SCHEMA);
    assert_eq!(attempts.len(), 1);
    let latency = attempts[0].payload["host_completion_latency_ms"]
        .as_i64()
        .unwrap();
    assert!(latency < 10000);
    host.shutdown().unwrap();
    drop(runtime);
    drop(host);

    // Reconstruct the released ledger schema with non-contiguous implicit IDs.
    journal.execute_batch(
        "BEGIN;
         DROP TRIGGER interrupt_settlement;
         ALTER TABLE runtime_task_budget_reservations RENAME TO new_ledger;
         CREATE TABLE runtime_task_budget_reservations(
             request_id TEXT NOT NULL REFERENCES runtime_reasoning_requests(request_id),
             retry_after TEXT NOT NULL, token_charge INTEGER NOT NULL CHECK(token_charge>=0),
             time_charge INTEGER NOT NULL CHECK(time_charge>=0), PRIMARY KEY(request_id,retry_after));
         INSERT INTO runtime_task_budget_reservations(rowid,request_id,retry_after,token_charge,time_charge)
             SELECT reservation_id*10+7,request_id,retry_after,token_charge,time_charge FROM new_ledger ORDER BY reservation_id DESC;
         DROP TABLE new_ledger;
         COMMIT;"
    ).unwrap();
    let ledger = || {
        journal.prepare(
            "SELECT rowid,request_id,retry_after,token_charge,time_charge FROM runtime_task_budget_reservations ORDER BY rowid"
        ).unwrap().query_map([], |row| Ok((
            row.get::<_, i64>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?,
            row.get::<_, i64>(3)?, row.get::<_, i64>(4)?
        ))).unwrap().collect::<Result<Vec<_>, _>>().unwrap()
    };
    let mut expected = ledger();
    assert_eq!(expected.len(), 2);
    assert_eq!((expected[0].0, expected[1].0), (17, 27));
    assert_eq!(expected[0].1, expected[1].1);
    assert!(expected[0].2.is_empty());
    assert!(!expected[1].2.is_empty());
    assert!(expected.iter().all(|row| (row.3, row.4) == (8, 10000)));

    let (mut host, mut runtime) = f.open();
    assert_eq!(ledger(), expected);
    let stable_ids: i64 = journal
        .query_row(
            "SELECT count(*) FROM runtime_task_budget_reservations WHERE reservation_id IN (17,27)",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(stable_ids, 2);
    until(&mut host, &mut runtime, 2000, |_, r| {
        r.report(0).unwrap().ready_for_review == 1
    });
    expected[1].3 = 3;
    expected[1].4 = latency;
    assert_eq!(ledger(), expected);
    assert_eq!(f.count("nearest", "attempts"), 2);

    until(&mut host, &mut runtime, 5000, |_, r| {
        r.report(0).unwrap().ready_for_review == 2
    });
    let rows = ledger();
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[..2], expected);
    assert!(rows[2].0 > expected[1].0);
    assert_ne!(rows[2].1, expected[1].1);
    assert_eq!(f.count("nearest", "attempts"), 3);
    host.shutdown().unwrap();
}
