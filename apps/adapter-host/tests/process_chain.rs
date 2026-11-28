#[path = "support/parallel.rs"]
mod parallel_support;
mod support;

use arcs::core::{Artifact, SequenceIdGenerator, SystemClock};
use arcs::core::{SchemaId, SubjectId};
use arcs::verification::{
    VerificationError, VerificationFinding, VerificationResult, VerificationService,
    VerificationVerdict, Verifier,
};
use arcs_host::Host;
use arcs_host::task_runtime::{RuntimeConfig, TaskRuntime};
use parallel_support::Fixture;
use serde_json::{Value, json};
use std::time::{Duration, Instant};

const CASE_SCHEMA: &str = "arcs.business_case.v1";
const RUN_SCHEMA: &str = "arcs.process_run.v1";

/// Zwei Instanzen und zwei Stufen: Die zweite Stufe prüft die erste unabhängig.
fn independent_steps() -> Value {
    json!([
        {"step_id":"untersuchen","title":"Untersuchen","route_id":"a","gate":{"gate":"open"}},
        {"step_id":"pruefen","title":"Pruefen","route_id":"b","gate":{"gate":"independent_verification"}}
    ])
}

/// Zwei Stufen, die dieselbe Instanz ausfuehrt: Die Pruefung ist nicht unabhängig.
fn same_instance_steps() -> Value {
    json!([
        {"step_id":"untersuchen","title":"Untersuchen","route_id":"a","gate":{"gate":"open"}},
        {"step_id":"pruefen","title":"Pruefen","route_id":"b","gate":{"gate":"independent_verification"}}
    ])
}

fn fixture() -> Fixture {
    let f = Fixture::new();
    f.peer("a", "", false);
    f.peer("b", "", false);
    f.route("a", "a");
    f.route("b", "b");
    let mut config = f.read("runtime.json");
    let child = config["routes"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|route| route["id"] == "b")
        .unwrap();
    child["dependencies"] = json!([{"route_id":"a","payload_fields":["value"]}]);
    child["budget"]["max_context_items"] = json!(4);
    f.write("runtime.json", config);
    f
}

fn with_chain(f: &Fixture, steps: Value) {
    let mut config = f.read("runtime.json");
    config["processes"] = json!([{
        "id":"kette-1",
        "template_id":"kette-1",
        "title":"Fehlerbehandlung",
        "steps":steps,
    }]);
    f.write("runtime.json", config);
}

fn until(host: &mut Host, runtime: &mut TaskRuntime, predicate: impl Fn(&TaskRuntime) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(25);
    loop {
        runtime.tick(host).unwrap();
        if predicate(runtime) {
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

fn case_of(host: &Host, case_id: &str) -> arcs::core::Artifact {
    host.store()
        .current(
            &SubjectId(format!("case:{case_id}")),
            &SchemaId(CASE_SCHEMA.into()),
        )
        .unwrap()
        .unwrap()
}

fn run_of(host: &Host, run_id: &str) -> arcs::core::Artifact {
    host.store()
        .current(
            &SubjectId(format!("process-run:{run_id}")),
            &SchemaId(RUN_SCHEMA.into()),
        )
        .unwrap()
        .unwrap()
}

/// Ein Pruefer, der das Ziel ohne Vorbehalt bestaetigt.
struct Pass;
impl Verifier for Pass {
    fn verify(&self, _: &Artifact) -> Result<VerificationResult, VerificationError> {
        Ok(VerificationResult {
            verdict: VerificationVerdict::Pass,
            findings: vec![VerificationFinding {
                check: "test.accepted".into(),
                verdict: VerificationVerdict::Pass,
                detail: "Der Vorschlag wurde geprueft.".into(),
            }],
        })
    }
}

#[test]
fn an_event_becomes_a_case_and_advances_the_chain() {
    let f = fixture();
    with_chain(&f, independent_steps());
    let (mut host, mut runtime) = f.open();

    until(&mut host, &mut runtime, |runtime| {
        runtime.report(0).unwrap().ready_for_review == 2
    });

    let report = runtime.report(0).unwrap();
    assert_eq!(report.process_chains.len(), 1);
    let chain = &report.process_chains[0];
    assert_eq!(chain.state, "completed");
    assert_eq!(chain.step_id, "pruefen");

    // Der Fall traegt die belegte Anforderung des Ereignisses.
    let case = case_of(&host, &chain.case_id);
    assert_eq!(case.payload["state"], "ready");
    let statements = case.payload["statements"].as_array().unwrap();
    assert_eq!(statements.len(), 1);
    assert_eq!(statements[0]["kind"], "requirement");
    assert_eq!(statements[0]["evidence"].as_array().unwrap().len(), 1);

    // Der Lauf hat beide Stufen mit unabhaengigen Belegen geschlossen.
    let run = run_of(&host, &chain.run_id);
    assert_eq!(run.payload["state"], "completed");
    let completed = run.payload["completed"].as_array().unwrap();
    assert_eq!(completed.len(), 2);
    assert_eq!(completed[0]["step_id"], "untersuchen");
    assert_eq!(completed[1]["step_id"], "pruefen");
    assert_ne!(
        completed[0]["performed_by"]["id"],
        completed[1]["performed_by"]["id"]
    );
}

#[test]
fn a_proposal_does_not_verify_itself_in_the_chain() {
    let f = fixture();
    // Beide Stufen laufen auf derselben Instanz.
    let mut config = f.read("runtime.json");
    let route = config["routes"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|route| route["id"] == "b")
        .unwrap();
    route["reasoner"]["adapter_id"] = json!("a");
    f.write("runtime.json", config);
    with_chain(&f, same_instance_steps());
    let (mut host, mut runtime) = f.open();

    until(&mut host, &mut runtime, |runtime| {
        runtime.report(0).unwrap().blocked_jobs == 1
    });

    let report = runtime.report(0).unwrap();
    assert_eq!(report.ready_for_review, 1);
    assert_eq!(report.blocked_jobs, 1);
    let chain = &report.process_chains[0];
    assert_eq!(chain.state, "blocked");
    assert_eq!(chain.step_id, "pruefen");
    assert!(chain.detail.as_ref().unwrap().contains("refused"));

    // Der Lauf bleibt vor der zweiten Stufe stehen.
    let run = run_of(&host, &chain.run_id);
    assert_eq!(run.payload["state"], "running");
    assert_eq!(run.payload["current_step"], 1);
    assert_eq!(run.payload["completed"].as_array().unwrap().len(), 1);
}

#[test]
fn a_step_without_its_evidence_stays_open() {
    let f = fixture();
    let steps = json!([
        {"step_id":"untersuchen","title":"Untersuchen","route_id":"a","gate":{"gate":"open"}},
        {"step_id":"pruefen","title":"Pruefen","route_id":"b",
         "required_evidence":["arcs.verification_report.v1"],
         "gate":{"gate":"evidence","schema_id":"arcs.verification_report.v1"}}
    ]);
    with_chain(&f, steps);
    let (mut host, mut runtime) = f.open();

    until(&mut host, &mut runtime, |runtime| {
        runtime.report(0).unwrap().blocked_jobs == 1
    });

    let report = runtime.report(0).unwrap();
    let chain = &report.process_chains[0];
    assert_eq!(chain.state, "blocked");
    assert!(chain.detail.as_ref().unwrap().contains("refused"));
    let run = run_of(&host, &chain.run_id);
    assert_eq!(run.payload["current_step"], 1);
}

#[test]
fn a_restart_does_not_duplicate_the_case_or_the_run() {
    let f = fixture();
    with_chain(&f, independent_steps());
    let (mut host, mut runtime) = f.open();
    until(&mut host, &mut runtime, |runtime| {
        runtime.report(0).unwrap().ready_for_review == 2
    });
    let report = runtime.report(0).unwrap();
    let chain = report.process_chains[0].clone();
    let cases = host
        .store()
        .history(
            &SubjectId(format!("case:{}", chain.case_id)),
            &SchemaId(CASE_SCHEMA.into()),
        )
        .unwrap()
        .len();
    let runs = host
        .store()
        .history(
            &SubjectId(format!("process-run:{}", chain.run_id)),
            &SchemaId(RUN_SCHEMA.into()),
        )
        .unwrap()
        .len();
    host.shutdown().unwrap();
    drop(runtime);
    drop(host);

    // Ein Neustart nimmt denselben Fall und denselben Lauf wieder auf.
    let (mut host, mut runtime) = f.open();
    until(&mut host, &mut runtime, |runtime| {
        runtime.report(0).unwrap().ready_for_review == 2
    });
    assert_eq!(
        host.store()
            .history(
                &SubjectId(format!("case:{}", chain.case_id)),
                &SchemaId(CASE_SCHEMA.into())
            )
            .unwrap()
            .len(),
        cases
    );
    assert_eq!(
        host.store()
            .history(
                &SubjectId(format!("process-run:{}", chain.run_id)),
                &SchemaId(RUN_SCHEMA.into()),
            )
            .unwrap()
            .len(),
        runs
    );
}

#[test]
fn a_route_without_a_chain_is_not_bound_to_a_case() {
    let f = fixture();
    let (mut host, mut runtime) = f.open();
    until(&mut host, &mut runtime, |runtime| {
        runtime.report(0).unwrap().ready_for_review == 2
    });
    let report = runtime.report(0).unwrap();
    assert!(report.process_chains.is_empty());
    assert!(
        host.store()
            .committed_after(0)
            .unwrap()
            .iter()
            .all(|committed| committed.artifact.schema_id.0 != CASE_SCHEMA)
    );
}

#[test]
fn a_blocked_step_advances_when_the_missing_evidence_arrives() {
    let f = fixture();
    let steps = json!([
        {"step_id":"untersuchen","title":"Untersuchen","route_id":"a","gate":{"gate":"open"}},
        {"step_id":"pruefen","title":"Pruefen","route_id":"b",
         "required_evidence":["arcs.verification_report.v1"],
         "gate":{"gate":"evidence","schema_id":"arcs.verification_report.v1"}}
    ]);
    with_chain(&f, steps);
    let (mut host, mut runtime) = f.open();

    until(&mut host, &mut runtime, |runtime| {
        runtime.report(0).unwrap().blocked_jobs == 1
    });
    let chain = runtime.report(0).unwrap().process_chains[0].clone();
    assert_eq!(chain.state, "blocked");

    // Der Vorschlag der zweiten Stufe liegt vor, sein Nachweis fehlt noch.
    let candidate = host
        .store()
        .committed_after(0)
        .unwrap()
        .into_iter()
        .map(|committed| committed.artifact)
        .find(|artifact| {
            artifact.created_by.id == "b"
                && artifact.schema_id.0 == "arcs.solution_candidate.nearest.v1"
        })
        .unwrap();

    // Der Nachweis kommt nach. Die Kette rückt ohne neue Aufgabe nach.
    let mut ids = SequenceIdGenerator::new("test");
    VerificationService::new(host.schemas(), host.store(), &mut ids, &SystemClock)
        .verify(&candidate.version_id, &Pass)
        .unwrap();

    until(&mut host, &mut runtime, |runtime| {
        runtime.report(0).unwrap().ready_for_review == 2
    });
    let report = runtime.report(0).unwrap();
    assert_eq!(report.blocked_jobs, 0);
    assert_eq!(report.process_chains[0].state, "completed");
    let run = run_of(&host, &report.process_chains[0].run_id);
    assert_eq!(run.payload["state"], "completed");
    assert_eq!(run.payload["completed"].as_array().unwrap().len(), 2);
}

#[test]
fn a_chain_needs_a_known_route_and_contract() {
    let f = fixture();
    let steps = json!([
        {"step_id":"untersuchen","title":"Untersuchen","route_id":"unknown","gate":{"gate":"open"}}
    ]);
    with_chain(&f, steps);
    let host = Host::open(f.directory.join("host.json")).unwrap();
    let error = match TaskRuntime::open(
        &host,
        RuntimeConfig::load(f.directory.join("runtime.json")).unwrap(),
    ) {
        Ok(_) => panic!("the chain must not start with an unknown route"),
        Err(error) => error,
    };
    assert!(error.to_string().contains("unknown route"));
}
