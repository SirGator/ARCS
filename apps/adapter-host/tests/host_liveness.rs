//! Nachweis der Lebensfähigkeit: ein Host, ein Artefaktnetz, eine Epoche.
#[path = "support/monitor.rs"]
#[allow(dead_code)]
mod monitoring;
mod support;
use arcs::core::{SchemaId, SubjectId};
use arcs::runtime::liveness::{HostActivity, LivenessService};
use arcs_host::Host;
use arcs_host::task_runtime::{RuntimeConfig, TaskRuntime};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// Schema des Herzschlags im Core.
const HEARTBEAT_SCHEMA: &str = "arcs.host_heartbeat.v1";

struct Fixture {
    directory: PathBuf,
}
impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let directory = std::env::temp_dir().join(format!(
            "arcs-host-liveness-{}-{}",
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
        ] {
            std::fs::copy(source.join(name), directory.join(name)).unwrap();
        }
        let fixture = Self { directory };
        fixture.write(
            "host.json",
            json!({"config_version":1,"database":"db/core.sqlite","schemas":[root.join("adapters/example-reasoner/schemas/task.schema.json"),root.join("adapters/example-reasoner/schemas/candidate.schema.json")],"adapters":[
            {"program":support::adapter_binary("arcs-json-input"),"profile":"input-profile.json","args":[{"path":"db/input.sqlite"}],"grant_file":"input-grant.json","timeout_ms":15000},
            {"program":support::adapter_binary("arcs-example-reasoner"),"profile":"solver-profile.json","args":[{"path":"db/solver.sqlite"}],"grant_file":"solver-grant.json","timeout_ms":15000}]}),
        );
        fixture.write("runtime.json", json!({"config_version":1,"runtime_id":"liveness-runtime","journal":"db/runtime.sqlite","interval_ms":5,"heartbeat_interval_ms":10,"heartbeat_max_age_ms":60000,"max_events_per_tick":1000,"max_jobs_per_tick":1,"max_pending_jobs":4,"routes":[{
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
    /// Zweite Instanz mit derselben Hostidentität und derselben Definition.
    ///
    /// Die Definition bleibt unverändert: Der Wechsel der Verkörperung ist
    /// kein Wechsel der Identität.
    fn second_config(&self) -> RuntimeConfig {
        self.write("runtime-2.json", self.read("runtime.json"));
        RuntimeConfig::load(self.directory.join("runtime-2.json")).unwrap()
    }
    fn runtime(&self, host: &Host) -> TaskRuntime {
        TaskRuntime::open(host, self.config()).unwrap()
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

/// Liest den gespeicherten Herzschlag einer Hostidentität.
fn heartbeat(host: &Host, host_id: &str) -> Option<Value> {
    host.store()
        .current(
            &SubjectId(format!("host-heartbeat:{host_id}")),
            &SchemaId(HEARTBEAT_SCHEMA.into()),
        )
        .unwrap()
        .map(|artifact| artifact.payload)
}

/// Liest die Herzschläge einer Hostidentität aus dem Core.
fn history(host: &Host, host_id: &str) -> Vec<arcs::runtime::liveness::HostHeartbeat> {
    LivenessService::new(host.store(), host.schemas(), &arcs::core::SystemClock)
        .history(host_id)
        .unwrap()
}

fn tick_until(
    host: &mut Host,
    runtime: &mut TaskRuntime,
    done: impl Fn(&arcs_host::task_runtime::TickReport) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let tick = runtime.tick(host).unwrap();
        if done(&tick) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "{:?}",
            runtime.report(0).unwrap()
        );
        std::thread::sleep(Duration::from_millis(3));
    }
}

#[test]
fn a_working_host_proves_its_liveness_in_the_core() {
    let fixture = Fixture::new();
    let mut host = fixture.host();
    let mut runtime = fixture.runtime(&host);
    fixture.enqueue(json!({"values":[1,2,3],"target":2}));

    tick_until(&mut host, &mut runtime, |tick| {
        !tick.ready_for_review.is_empty()
    });

    let beat = heartbeat(&host, "liveness-runtime").expect("heartbeat is stored in the core");
    assert_eq!(beat["host_id"], "liveness-runtime");
    assert_eq!(beat["epoch"], 1);
    assert_eq!(beat["activity"], "working");
    assert_eq!(beat["active_tasks"], 1);
    assert_eq!(beat["model_calls"], 1);
}

#[test]
fn a_waiting_host_reports_no_inference() {
    let fixture = Fixture::new();
    let mut host = fixture.host();
    let mut runtime = fixture.runtime(&host);

    // Der Host wartet, bis die Frist des Herzschlags abgelaufen ist.
    let deadline = Instant::now() + Duration::from_secs(10);
    while heartbeat(&host, "liveness-runtime").is_none() {
        runtime.tick(&mut host).unwrap();
        assert!(Instant::now() < deadline, "no heartbeat was written");
        std::thread::sleep(Duration::from_millis(5));
    }

    let beat = heartbeat(&host, "liveness-runtime").unwrap();
    assert_eq!(beat["activity"], "waiting");
    assert_eq!(beat["active_tasks"], 0);
    assert_eq!(beat["model_calls"], 0);
    assert_eq!(beat["waiting_tasks"], 0);
}

#[test]
fn the_status_names_the_instance_and_its_state() {
    let fixture = Fixture::new();
    let mut host = fixture.host();
    let mut runtime = fixture.runtime(&host);
    let deadline = Instant::now() + Duration::from_secs(10);
    while heartbeat(&host, "liveness-runtime").is_none() {
        runtime.tick(&mut host).unwrap();
        assert!(Instant::now() < deadline, "no heartbeat was written");
        std::thread::sleep(Duration::from_millis(5));
    }

    let report = runtime.liveness_report(&host).unwrap();
    assert_eq!(report.host_id, "liveness-runtime");
    assert_eq!(report.epoch, 1);
    assert_eq!(report.activity, "waiting");
    assert_eq!(report.liveness, "alive");
    assert!(report.last_seen.is_some());
}

#[test]
fn a_second_instance_of_the_same_installation_is_refused() {
    let fixture = Fixture::new();
    let host = fixture.host();
    let _first = fixture.runtime(&host);

    // Das Journal ist exklusiv: Zwei Instanzen derselben Installation
    // bearbeiten dieselbe Aufgabenwarteschlange nicht gleichzeitig.
    let error = match TaskRuntime::open(&host, fixture.second_config()) {
        Ok(_) => panic!("a second instance was accepted"),
        Err(error) => error,
    };
    assert!(
        error.to_string().contains("journal"),
        "unexpected error: {error:?}"
    );
}

#[test]
fn a_restarted_instance_takes_the_next_epoch() {
    let fixture = Fixture::new();
    let mut host = fixture.host();
    let mut first = fixture.runtime(&host);
    let deadline = Instant::now() + Duration::from_secs(10);
    while heartbeat(&host, "liveness-runtime").is_none() {
        first.tick(&mut host).unwrap();
        assert!(Instant::now() < deadline, "no heartbeat was written");
        std::thread::sleep(Duration::from_millis(5));
    }
    first.stop_liveness(&host).unwrap();
    assert_eq!(
        heartbeat(&host, "liveness-runtime").unwrap()["activity"],
        "stopping"
    );
    drop(first);

    // Der Wiederanlauf beginnt in einer neuen Epoche und überschreibt den
    // Stand der vorherigen Verkörperung nicht.
    let mut second = TaskRuntime::open(&host, fixture.second_config()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while heartbeat(&host, "liveness-runtime").unwrap()["epoch"] != 2 {
        second.tick(&mut host).unwrap();
        assert!(
            Instant::now() < deadline,
            "the restart did not take a new epoch"
        );
        std::thread::sleep(Duration::from_millis(5));
    }

    let beats = history(&host, "liveness-runtime");
    assert_eq!(beats.last().unwrap().epoch, 2);
    assert_eq!(beats.last().unwrap().previous_epoch, Some(1));
    assert!(
        beats
            .iter()
            .any(|beat| beat.activity == HostActivity::Stopping)
    );
}

#[test]
fn the_monitor_reports_the_liveness_of_the_instance() {
    let fixture = Fixture::new();
    let mut monitor = monitoring::Monitor::start(&fixture.directory);
    let snapshot = monitor
        .until(|event| event["event"] == "snapshot" && event["liveness"]["liveness"] == "alive");
    assert_eq!(snapshot["liveness"]["host_id"], "liveness-runtime");
    assert_eq!(snapshot["liveness"]["epoch"], 1);
    assert_eq!(snapshot["liveness"]["activity"], "waiting");
    monitor.stop();
}
