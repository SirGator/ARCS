//! Nachweis der Verbrauchsmessung: eine Instanz, mehrere Tätigkeiten, ein Zähler.
#[path = "support/parallel.rs"]
mod parallel_support;
mod support;
use arcs_host::Host;
use arcs_host::task_runtime::{RuntimeConfig, TaskRuntime};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

struct Fixture {
    directory: PathBuf,
}
impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let directory = std::env::temp_dir().join(format!(
            "arcs-resource-usage-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&directory).unwrap();
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
        let source = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("config/roles");
        for name in [
            "input-profile.json",
            "input-grant.json",
            "solver-profile.json",
            "solver-grant.json",
            "model-profile.json",
            "model-grant.json",
        ] {
            std::fs::copy(source.join(name), directory.join(name)).unwrap();
        }
        let fixture = Self { directory };
        fixture.write(
            "host.json",
            json!({"config_version":1,"database":"db/core.sqlite","schemas":[root.join("adapters/example-reasoner/schemas/task.schema.json"),root.join("adapters/example-reasoner/schemas/candidate.schema.json")],"adapters":[
            {"program":support::adapter_binary("arcs-json-input"),"profile":"input-profile.json","args":[{"path":"db/input.sqlite"}],"grant_file":"input-grant.json","timeout_ms":15000},
            {"program":support::adapter_binary("arcs-example-reasoner"),"profile":"solver-profile.json","args":[{"path":"db/solver.sqlite"}],"grant_file":"solver-grant.json","timeout_ms":15000},
            {"program":support::adapter_binary("arcs-example-reasoner"),"profile":"model-profile.json","args":[{"path":"db/model.sqlite"}],"grant_file":"model-grant.json","timeout_ms":15000}]}),
        );
        fixture.write("runtime.json", json!({"config_version":1,"runtime_id":"resource-runtime","journal":"db/runtime.sqlite","interval_ms":5,"max_events_per_tick":1000,"max_jobs_per_tick":1,"max_pending_jobs":4,"routes":[{
            "id":"solve","source":{"adapter_id":"example.input","capability_id":"task.input"},"input_schema_id":"arcs.task.nearest.v1","payload_fields":["values","target"],
            "reasoner":{"adapter_id":"example.solver","capability_id":"solution.propose"},"method":"solver","objective":"Find the nearest listed value","target_schema_id":"arcs.solution_candidate.nearest.v1","allowed_capabilities":[],"constraints":{},
            "budget":{"max_context_items":1,"max_context_bytes":8192,"max_output_bytes":4096,"max_candidates":1,"max_runtime_ms":1000,"max_iterations":4096,"max_output_tokens":null}}]}));
        let profile = fixture.read("input-profile.json");
        let mut config = fixture.read("runtime.json");
        config["routes"][0]["source"]["capability_id"] = profile["capability_id"].clone();
        fixture.write("runtime.json", config);
        fixture
    }
    fn read(&self, name: &str) -> Value {
        serde_json::from_slice(&std::fs::read(self.directory.join(name)).unwrap()).unwrap()
    }
    fn write(&self, name: &str, value: Value) {
        std::fs::write(
            self.directory.join(name),
            serde_json::to_vec(&value).unwrap(),
        )
        .unwrap();
    }
    fn host(&self) -> Host {
        Host::open(self.directory.join("host.json")).unwrap()
    }
    fn config(&self) -> RuntimeConfig {
        RuntimeConfig::load(self.directory.join("runtime.json")).unwrap()
    }
    fn runtime(&self, host: &Host) -> TaskRuntime {
        TaskRuntime::open(host, self.config()).unwrap()
    }
    fn db(&self, name: &str) -> rusqlite::Connection {
        let db =
            rusqlite::Connection::open(self.directory.join(format!("db/{name}.sqlite"))).unwrap();
        db.busy_timeout(Duration::from_secs(2)).unwrap();
        db
    }
    fn enqueue(&self, event: Value) -> std::process::Output {
        self.write("event.json", event);
        std::process::Command::new(support::adapter_binary("arcs-json-input"))
            .arg("--enqueue")
            .arg(self.directory.join("input-profile.json"))
            .arg(self.directory.join("db/input.sqlite"))
            .arg(self.directory.join("event.json"))
            .output()
            .unwrap()
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.directory);
    }
}

fn tick_until(
    host: &mut Host,
    runtime: &mut TaskRuntime,
    done: impl Fn(&arcs_host::task_runtime::TickReport) -> bool,
) -> arcs_host::task_runtime::TickReport {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let tick = runtime.tick(host).unwrap();
        if done(&tick) {
            return tick;
        }
        assert!(
            Instant::now() < deadline,
            "{:?}",
            runtime.report(0).unwrap()
        );
        std::thread::sleep(Duration::from_millis(3));
    }
}

/// Liest den gespeicherten Verbrauch eines Geltungsbereichs aus dem Core.
fn usage_of(
    host: &Host,
    scope: arcs::runtime::resources::ResourceScope,
) -> Option<arcs::runtime::resources::ResourceUsage> {
    arcs::runtime::resources::ResourceMeter::new(
        host.store(),
        host.schemas(),
        &arcs::core::SystemClock,
    )
    .usage(&scope)
    .unwrap()
}

#[test]
fn a_task_reports_its_measured_consumption() {
    let fixture = Fixture::new();
    let mut host = fixture.host();
    let mut runtime = fixture.runtime(&host);
    let tick = tick_until(&mut host, &mut runtime, |tick| {
        !tick.ready_for_review.is_empty()
    });
    let done = &tick.ready_for_review[0];

    let scope =
        arcs::runtime::resources::ResourceScope::runtime_task("resource-runtime", done.sequence);
    let subject = scope.subject();
    let usage = usage_of(&host, scope).expect("the task reports its consumption");
    assert_eq!(usage.model_calls, 1);
    assert_eq!(usage.operations, 1);
    assert_eq!(usage.samples, 1);
    assert_eq!(usage.scope.kind.as_str(), "task");
    assert_eq!(usage.scope.id, done.sequence.to_string());
    // Die Messung ist ein Core-Artefakt und damit belegt.
    assert_eq!(usage.scope.runtime_id.as_deref(), Some("resource-runtime"));
    assert!(
        host.store()
            .current(
                &subject,
                &arcs::core::SchemaId(arcs::runtime::resources::SCHEMA.into())
            )
            .unwrap()
            .is_some()
    );
    host.shutdown().unwrap();
}

#[test]
fn the_shared_service_counts_the_calls_of_all_tasks() {
    let fixture = Fixture::new();
    let mut host = fixture.host();
    let mut runtime = fixture.runtime(&host);
    tick_until(&mut host, &mut runtime, |tick| {
        !tick.ready_for_review.is_empty()
    });
    let event = json!({"id":"second-task","subject":"second-task","reference":"task:second","payload":{"values":[1,2,3],"target":2.5}});
    let output = fixture.enqueue(event);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    tick_until(&mut host, &mut runtime, |tick| {
        !tick.ready_for_review.is_empty()
    });

    let service = arcs::runtime::resources::ResourceScope::service("resource-runtime");
    let usage = usage_of(&host, service).expect("the service counts its calls");
    assert_eq!(usage.model_calls, 2);
    assert_eq!(usage.samples, 2);
    host.shutdown().unwrap();
}

#[test]
fn the_report_lists_tasks_and_the_shared_service() {
    let fixture = Fixture::new();
    let mut host = fixture.host();
    let mut runtime = fixture.runtime(&host);
    let tick = tick_until(&mut host, &mut runtime, |tick| {
        !tick.ready_for_review.is_empty()
    });
    let done = &tick.ready_for_review[0];

    let reports = runtime.resource_usages(&host).unwrap();
    assert_eq!(reports.len(), 2);
    let task = reports
        .iter()
        .find(|report| report.kind == "task")
        .expect("the task scope is reported");
    assert_eq!(task.id, done.sequence.to_string());
    assert_eq!(task.model_calls, 1);
    let service = reports
        .iter()
        .find(|report| report.kind == "service")
        .expect("the service scope is reported");
    assert_eq!(service.id, "resource-runtime");
    assert_eq!(service.model_calls, 1);
    host.shutdown().unwrap();
}

#[test]
fn further_ticks_do_not_count_the_same_call_twice() {
    let fixture = Fixture::new();
    let mut host = fixture.host();
    let mut runtime = fixture.runtime(&host);
    tick_until(&mut host, &mut runtime, |tick| {
        !tick.ready_for_review.is_empty()
    });
    for _ in 0..3 {
        runtime.tick(&mut host).unwrap();
    }

    let scope = arcs::runtime::resources::ResourceScope::service("resource-runtime");
    let usage = usage_of(&host, scope).expect("the service counts its calls");
    assert_eq!(usage.model_calls, 1);
    assert_eq!(usage.samples, 1);
    host.shutdown().unwrap();
}

#[test]
fn a_restart_keeps_the_measured_consumption() {
    let fixture = Fixture::new();
    let before = {
        let mut host = fixture.host();
        let mut runtime = fixture.runtime(&host);
        tick_until(&mut host, &mut runtime, |tick| {
            !tick.ready_for_review.is_empty()
        });
        let usage = usage_of(
            &host,
            arcs::runtime::resources::ResourceScope::service("resource-runtime"),
        )
        .expect("the service counts its calls");
        host.shutdown().unwrap();
        usage
    };

    let mut host = fixture.host();
    let mut runtime = fixture.runtime(&host);
    let after = usage_of(
        &host,
        arcs::runtime::resources::ResourceScope::service("resource-runtime"),
    )
    .expect("the service keeps its counter");
    assert_eq!(after.model_calls, before.model_calls);
    assert_eq!(after.samples, before.samples);
    // Ein Neustart zählt nicht erneut.
    runtime.tick(&mut host).unwrap();
    let unchanged = usage_of(
        &host,
        arcs::runtime::resources::ResourceScope::service("resource-runtime"),
    )
    .expect("the service keeps its counter");
    assert_eq!(unchanged.model_calls, before.model_calls);
    host.shutdown().unwrap();
}

#[test]
fn a_replayed_completion_does_not_count_the_call_twice() {
    let fixture = Fixture::new();
    let mut host = fixture.host();
    let mut runtime = fixture.runtime(&host);
    tick_until(&mut host, &mut runtime, |tick| {
        !tick.ready_for_review.is_empty()
    });
    let before = usage_of(
        &host,
        arcs::runtime::resources::ResourceScope::service("resource-runtime"),
    )
    .expect("the service counts its calls");
    host.shutdown().unwrap();
    drop(runtime);
    drop(host);

    // Crash-Fenster: Der Core hat das Ergebnis gespeichert, die betriebliche
    // Fertigstellung aber nicht. Die Aufgabe wird erneut bearbeitet.
    fixture
        .db("runtime")
        .execute(
            "UPDATE runtime_jobs SET state='running',result_json=NULL",
            [],
        )
        .unwrap();

    let mut host = fixture.host();
    let mut runtime = fixture.runtime(&host);
    runtime.tick(&mut host).unwrap();
    let after = usage_of(
        &host,
        arcs::runtime::resources::ResourceScope::service("resource-runtime"),
    )
    .expect("the service counts its calls");
    // Die gespeicherte Antwort wird ohne neuen Aufruf wiedergegeben. Sie
    // bindet keine Ressourcen erneut.
    assert_eq!(after.model_calls, before.model_calls);
    assert_eq!(after.samples, before.samples);
    host.shutdown().unwrap();
}

#[test]
fn a_task_without_a_finished_call_reports_no_consumption() {
    let fixture = Fixture::new();
    let mut host = fixture.host();
    let mut runtime = fixture.runtime(&host);
    // Ohne Ereignis gibt es keine Aufgabe und damit keinen Verbrauch.
    runtime.tick(&mut host).unwrap();

    let scope = arcs::runtime::resources::ResourceScope::runtime_task("resource-runtime", 1);
    assert!(usage_of(&host, scope).is_none());
    let service = arcs::runtime::resources::ResourceScope::service("resource-runtime");
    assert!(usage_of(&host, service).is_none());
    assert!(runtime.resource_usages(&host).unwrap().is_empty());
    host.shutdown().unwrap();
}

#[test]
fn coverage_distinguishes_reported_zero_from_missing_and_survives_replay() {
    use arcs::adapters::{AdapterId, CapabilityId, CapabilityRef};
    use arcs::reasoning::attempts::AttemptQuery;
    use arcs::runtime::resources::{ResourceCoverage, ResourceScope};
    use arcs_host::task_runtime::queue::{TaskQueueQuery, TaskQueueScope};

    fn finish(host: &mut Host, runtime: &mut TaskRuntime) {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            runtime.tick(host).unwrap();
            let report = runtime.report(0).unwrap();
            if report.ready_for_review == 3 && report.failed_jobs == 1 {
                return;
            }
            assert!(Instant::now() < deadline, "{report:?}");
            std::thread::sleep(Duration::from_millis(3));
        }
    }

    let f = parallel_support::Fixture::new();
    let cases = [
        ("measured", Some(13)),
        ("zero", Some(0)),
        ("missing", None),
        ("failed", None),
    ];
    for (id, tokens) in cases {
        f.peer(id, if id == "failed" { "fail" } else { "normal" }, false);
        f.route(id, id);
        let mut profile = f.read(&format!("{id}.json"));
        profile["output_tokens"] = json!(tokens);
        f.write(&format!("{id}.json"), profile);
        let grant = format!("{id}-grant.json");
        let mut config = f.read(&grant);
        config["reasoning_limits_v2"]["resources"]["max_output_tokens"] = json!(64);
        f.write(&grant, config);
    }
    let mut config = f.read("runtime.json");
    for route in config["routes"].as_array_mut().unwrap() {
        route["budget"]["max_output_tokens"] = json!(64);
    }
    f.write("runtime.json", config);

    let (mut host, mut runtime) = f.open();
    finish(&mut host, &mut runtime);
    let attempts = host
        .reasoning_attempts(&AttemptQuery {
            capabilities: cases
                .iter()
                .map(|(id, _)| CapabilityRef {
                    adapter_id: AdapterId((*id).into()),
                    capability_id: CapabilityId("solution.propose".into()),
                })
                .collect(),
            after_sequence: 0,
            limit: cases.len(),
        })
        .unwrap()
        .attempts;
    assert_eq!(attempts.len(), cases.len());
    let tasks = runtime
        .task_queue(TaskQueueQuery {
            scope: TaskQueueScope::All,
            after_sequence: 0,
            through_sequence: None,
            limit: 4,
        })
        .unwrap()
        .tasks;
    assert_eq!(tasks.len(), cases.len());
    let mut snapshots = Vec::new();
    let mut total_latency = 0;
    for (id, tokens) in cases {
        let sequence = tasks.iter().find(|t| t.route_id == id).unwrap().sequence;
        let usage = usage_of(
            &host,
            ResourceScope::runtime_task("parallel-test", sequence),
        )
        .unwrap();
        let attempt = &attempts
            .iter()
            .find(|entry| entry.attempt.capability.adapter_id.0 == id)
            .unwrap()
            .attempt;
        let latency = attempt
            .host_completion_latency_ms
            .expect("the host timed the dispatched call");
        assert_eq!(usage.model_calls, 1, "{id}");
        assert_eq!(usage.samples, 1, "{id}");
        assert_eq!(usage.context_tokens, tokens.unwrap_or(0), "{id}");
        assert_eq!(usage.wall_clock_ms, latency, "{id}");
        assert_eq!(usage.cost_micros, 0, "{id}");
        assert_eq!(
            usage.coverage,
            ResourceCoverage {
                context_tokens: u64::from(tokens.is_some()),
                wall_clock_ms: 1,
                cost_micros: 0,
                legacy_samples: 0
            },
            "{id}"
        );
        total_latency += latency;
        snapshots.push(usage);
    }
    let service = usage_of(&host, ResourceScope::service("parallel-test")).unwrap();
    assert_eq!((service.model_calls, service.samples), (4, 4));
    assert_eq!(
        (
            service.context_tokens,
            service.wall_clock_ms,
            service.cost_micros
        ),
        (13, total_latency, 0)
    );
    assert_eq!(
        service.coverage,
        ResourceCoverage {
            context_tokens: 2,
            wall_clock_ms: 4,
            cost_micros: 0,
            legacy_samples: 0
        }
    );
    snapshots.push(service);
    let reports = runtime.resource_usages(&host).unwrap();
    assert_eq!(reports.len(), snapshots.len());
    for usage in &snapshots {
        let report = reports
            .iter()
            .find(|r| r.kind == usage.scope.kind.as_str() && r.id == usage.scope.id)
            .unwrap();
        assert_eq!(report.coverage, usage.coverage);
    }
    host.shutdown().unwrap();
    drop((runtime, host));

    // Both successful and failed Core receipts survived the lost local checkpoints.
    let journal = rusqlite::Connection::open(f.directory.join("runtime.sqlite")).unwrap();
    assert_eq!(
        journal
            .execute(
                "UPDATE runtime_jobs SET state='running',result_json=NULL,error=NULL",
                []
            )
            .unwrap(),
        cases.len()
    );
    drop(journal);
    let (mut host, mut runtime) = f.open();
    finish(&mut host, &mut runtime);
    for usage in snapshots {
        assert_eq!(usage_of(&host, usage.scope.clone()).unwrap(), usage);
    }
    for (id, _) in cases {
        assert_eq!(f.count(id, "attempts"), 1, "{id}");
    }
    host.shutdown().unwrap();
}
