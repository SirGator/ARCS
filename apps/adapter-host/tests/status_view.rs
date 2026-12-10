//! Autorisierte Sicht auf die eigene Arbeit: ein Core, mehrere Tätigkeiten.
//!
//! Der Test deckt zwei Anforderungen:
//!
//! - **TEST-06:** Ein laufender Hintergrundtask mit externem Prozess bleibt
//!   aktiv, während dieselbe Instanz eine persönliche Anfrage beantwortet und
//!   einen autorisierten Statusbericht liefert. Danach läuft der Hintergrundtask
//!   korrekt weiter – ohne zweiten Core und ohne Kontextvermischung.
//! - **TEST-07:** Eine autorisierte bereichsübergreifende Abfrage gelingt;
//!   nicht autorisierte Daten bleiben auch über Verweise, Zusammenfassungen
//!   und abgelegte Belege unzugänglich.

#[path = "support/parallel.rs"]
mod parallel_support;
mod support;

use arcs_host::Host;
use arcs_host::operator_command::{CommandReceipt, OperatorCommand};
use arcs_host::task_runtime::TaskRuntime;
use arcs_host::task_runtime::status::{StatusCommand, StatusReport};
use parallel_support::Fixture;
use serde_json::Value;
use std::time::{Duration, Instant};

/// Liest den Stand der Aufgaben bis zur erfüllten Bedingung.
fn until(
    host: &mut Host,
    runtime: &mut TaskRuntime,
    mut condition: impl FnMut(&TaskRuntime) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        runtime.tick(host).unwrap();
        if condition(runtime) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "the instance made no progress: {:?}",
            runtime.report(0).unwrap()
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Beantwortet eine Statusanfrage über den Operatorbefehl des Hosts.
fn status(runtime: &mut TaskRuntime, host: &mut Host, command: StatusCommand) -> StatusReport {
    match OperatorCommand::Status(command)
        .apply(runtime, host)
        .unwrap()
        .expect("the status command answers with a report")
    {
        CommandReceipt::Status(report) => report,
        _ => panic!("the status command answers with a status report"),
    }
}

/// Eine Anfrage der persönlichen Assistenz.
fn personal(request: &str) -> StatusCommand {
    StatusCommand {
        requester: "assistant-1".into(),
        role_id: "personal".into(),
        // Die Assistenz trägt die Fähigkeit ihrer Rolle: Sie darf die
        // eigene Arbeit sehen, nicht die fremde.
        capabilities: vec!["personal/solution.propose".into()],
        permissions: vec![],
        max_classification: arcs::core::Classification::Internal,
        purpose: request.into(),
        runtime_id: None,
        limit: None,
    }
}

/// Eine Anfrage einer Rolle, die weder selbst arbeitet noch eine
/// ausdrückliche Berechtigung trägt.
fn foreign(request: &str) -> StatusCommand {
    StatusCommand {
        requester: "guest-1".into(),
        role_id: "guest".into(),
        capabilities: vec![],
        permissions: vec![],
        max_classification: arcs::core::Classification::Internal,
        purpose: request.into(),
        runtime_id: None,
        limit: None,
    }
}

#[test]
fn a_background_task_stays_alive_while_the_same_instance_answers_a_personal_request() {
    let fixture = Fixture::new();
    // Der Hintergrundtask läuft in einem externen Prozess, der auf eine
    // Freigabe wartet. Die persönliche Tätigkeit nutzt einen zweiten
    // Reasoner und läuft unabhängig weiter.
    fixture.peer("background", "gate", false);
    fixture.route("background", "background");
    fixture.peer("personal", "normal", false);
    fixture.route("personal", "personal");
    let (mut host, mut runtime) = fixture.open();

    // Der Hintergrundtask ist im externen Prozess angekommen und wartet dort.
    until(&mut host, &mut runtime, |_| fixture.started("background"));
    // Die persönliche Tätigkeit desselben Ereignisses läuft unabhängig.
    until(&mut host, &mut runtime, |runtime| {
        runtime.report(0).unwrap().ready_for_review == 1
    });

    // Während der Hintergrundtask wartet, beantwortet dieselbe Instanz eine
    // persönliche Anfrage und liefert einen autorisierten Statusbericht.
    let report = status(&mut runtime, &mut host, personal("stand"));
    assert_eq!(
        report.entries.len(),
        1,
        "the assistant sees its own work, not the company work"
    );
    let own = report
        .entries
        .iter()
        .find(|entry| entry.route_id == "personal")
        .expect("the personal activity is reported");
    assert_eq!(own.status.as_str(), "open_decision");
    assert_eq!(own.task_sequence, 2);
    assert!(
        report
            .entries
            .iter()
            .all(|entry| entry.route_id != "background"),
        "the assistant must not see the company activity"
    );

    // Mit ausdrücklicher Berechtigung sieht die Assistenz beide Tätigkeiten
    // derselben Instanz: Der Hintergrundtask läuft, die persönliche
    // Tätigkeit ist abgeschlossen.
    let mut command = personal("stand");
    command.permissions = vec![arcs::runtime::work_context::PERMISSION_READ_ALL.into()];
    let report = status(&mut runtime, &mut host, command);
    assert_eq!(report.entries.len(), 2, "both activities are visible");
    let background = report
        .entries
        .iter()
        .find(|entry| entry.route_id == "background")
        .expect("the background activity is reported");
    assert_eq!(background.status.as_str(), "running");
    assert_eq!(background.state, "running");
    assert_eq!(background.task_sequence, 1);
    let own = report
        .entries
        .iter()
        .find(|entry| entry.route_id == "personal")
        .expect("the personal activity is reported");
    assert_eq!(own.status.as_str(), "open_decision");
    assert_ne!(own.context_id, background.context_id);
    assert_ne!(own.context_version, background.context_version);

    // Der Hintergrundtask läuft währenddessen unverändert weiter: Es wurde
    // nichts gestartet, nichts beendet und nichts wiederholt.
    assert_eq!(fixture.count("background", "attempts"), 1);
    assert_eq!(runtime.report(0).unwrap().pending_jobs, 1);

    // Der Beleg der Freigabe nennt Zustände, keine Nutzdaten.
    let receipt = host
        .store()
        .get(&arcs::core::VersionId(report.receipt_version_id.clone()))
        .unwrap()
        .expect("the release receipt is stored");
    assert_eq!(receipt.schema_id.0, arcs::runtime::release::SCHEMA);
    assert!(receipt.payload.get("entries").is_some());
    assert!(!receipt.payload.to_string().contains("private_note"));

    // Nach der Freigabe läuft der Hintergrundtask korrekt weiter.
    fixture.release("background");
    until(&mut host, &mut runtime, |runtime| {
        runtime.report(0).unwrap().ready_for_review == 2
    });
    assert_eq!(fixture.count("background", "results"), 1);

    // Der Statusbericht nach der Freigabe nennt den abgeschlossenen Stand.
    let mut command = personal("stand");
    command.permissions = vec![arcs::runtime::work_context::PERMISSION_READ_ALL.into()];
    let report = status(&mut runtime, &mut host, command);
    let background = report
        .entries
        .iter()
        .find(|entry| entry.route_id == "background")
        .expect("the background activity is reported");
    assert_eq!(background.state, "ready_for_review");
    assert_eq!(background.status.as_str(), "open_decision");

    // Beide Tätigkeiten teilen sich einen Core, einen Store und eine
    // Runtime: Es gibt keinen zweiten Bestand.
    let contexts = runtime.work_contexts(&host).unwrap();
    assert_eq!(contexts.len(), 2);
    let mut ids: Vec<&str> = contexts
        .iter()
        .map(|entry| entry.route_id.as_str())
        .collect();
    ids.sort_unstable();
    assert_eq!(ids, vec!["background", "personal"]);
    host.shutdown().unwrap();
}

#[test]
fn an_authorised_query_crosses_roles_and_an_unauthorised_one_sees_nothing() {
    let fixture = Fixture::new();
    fixture.peer("company", "normal", false);
    fixture.route("company", "company");
    fixture.peer("personal", "normal", false);
    fixture.route("personal", "personal");
    let (mut host, mut runtime) = fixture.open();
    until(&mut host, &mut runtime, |runtime| {
        runtime.report(0).unwrap().ready_for_review == 2
    });

    // Eine Rolle, die weder selbst arbeitet noch eine Berechtigung trägt,
    // sieht nichts: Der Blick auf fremde Arbeit ist eine Ausnahme.
    let report = status(&mut runtime, &mut host, foreign("stand"));
    assert!(
        report.entries.is_empty(),
        "an unrelated role must not see any work: {:?}",
        report.entries
    );

    // Die Assistenz darf ohne ausdrückliche Berechtigung nur ihre eigene
    // Rolle sehen: Die Arbeit der fremden Rolle bleibt verborgen.
    let report = status(&mut runtime, &mut host, personal("stand"));
    assert!(
        report
            .entries
            .iter()
            .all(|entry| entry.route_id == "personal"),
        "a foreign role must not see the company work: {:?}",
        report.entries
    );

    // Die ausdrückliche Berechtigung über die Rolle hinaus gelingt.
    let mut command = personal("stand");
    command.permissions = vec![arcs::runtime::work_context::PERMISSION_READ_ALL.into()];
    let report = status(&mut runtime, &mut host, command);
    assert_eq!(report.entries.len(), 2);
    assert!(
        report
            .entries
            .iter()
            .any(|entry| entry.route_id == "company")
    );

    // Der Beleg der abgewiesenen Anfrage nennt die Ablehnung, aber keinen
    // fremden Stand und keine Nutzdaten.
    let rejected = status(&mut runtime, &mut host, foreign("stand"));
    let receipt = host
        .store()
        .get(&arcs::core::VersionId(rejected.receipt_version_id.clone()))
        .unwrap()
        .expect("the release receipt is stored");
    assert_eq!(receipt.payload["entries"].as_array().unwrap().len(), 0);
    assert!(
        receipt.provenance.as_ref().unwrap().parents.is_empty(),
        "a rejected release must not link to the foreign context"
    );
    let encoded = serde_json::to_string(&receipt.payload).unwrap();
    assert!(
        !encoded.contains("private_note") && !encoded.contains("not selected for reasoning"),
        "the receipt must not carry foreign content: {encoded}"
    );
    let reported = serde_json::to_string(&rejected).unwrap();
    assert!(
        !reported.contains("private_note") && !reported.contains("not selected for reasoning"),
        "the report must not carry foreign content: {reported}"
    );

    // Kein Freigabebeleg des Bestands trägt den fremden Inhalt. Die
    // Ablehnung ist selbst ein Beleg – er darf die fremde Tätigkeit weder
    // nennen noch mit ihr verknüpfen.
    for committed in host.store().committed_after(0).unwrap() {
        if committed.artifact.schema_id.0 != arcs::runtime::release::SCHEMA {
            continue;
        }
        let text = committed.artifact.payload.to_string();
        assert!(
            !text.contains("not selected for reasoning"),
            "the foreign payload leaked into the receipt {}",
            committed.artifact.artifact_id.0
        );
    }
    host.shutdown().unwrap();
}

#[test]
fn a_status_request_without_purpose_or_authority_is_refused() {
    let fixture = Fixture::new();
    fixture.peer("company", "normal", false);
    fixture.route("company", "company");
    let (mut host, mut runtime) = fixture.open();
    until(&mut host, &mut runtime, |runtime| {
        runtime.report(0).unwrap().ready_for_review == 1
    });

    // Eine Anfrage ohne Zweck ist kein gültiger Vorgang.
    let mut command = personal("stand");
    command.purpose = "   ".into();
    let error = match OperatorCommand::Status(command).apply(&mut runtime, &mut host) {
        Ok(_) => panic!("a request without purpose must be refused"),
        Err(error) => error,
    };
    assert!(matches!(error, arcs_host::HostError::InvalidConfig(_)));

    // Eine Anfrage ohne Rolle ist ebenfalls kein gültiger Vorgang.
    let mut command = personal("stand");
    command.role_id = String::new();
    let error = match OperatorCommand::Status(command).apply(&mut runtime, &mut host) {
        Ok(_) => panic!("a request without role must be refused"),
        Err(error) => error,
    };
    assert!(matches!(error, arcs_host::HostError::InvalidConfig(_)));
    host.shutdown().unwrap();
}

#[test]
fn the_release_receipt_names_the_rules_that_were_applied() {
    let fixture = Fixture::new();
    fixture.peer("company", "normal", false);
    fixture.route("company", "company");
    let (mut host, mut runtime) = fixture.open();
    until(&mut host, &mut runtime, |runtime| {
        runtime.report(0).unwrap().ready_for_review == 1
    });

    let mut command = personal("stand");
    command.permissions = vec![arcs::runtime::work_context::PERMISSION_READ_ALL.into()];
    let report = status(&mut runtime, &mut host, command);
    let receipt: Value = host
        .store()
        .get(&arcs::core::VersionId(report.receipt_version_id.clone()))
        .unwrap()
        .unwrap()
        .payload;
    assert_eq!(receipt["requester"], "assistant-1");
    assert_eq!(receipt["purpose"], "stand");
    assert_eq!(receipt["role_id"], "personal");
    assert_eq!(receipt["max_classification"], "internal");
    assert_eq!(receipt["entries"].as_array().unwrap().len(), 1);
    // Die Herkunft des Belegs sind die freigegebenen Arbeitsstände.
    let artifact = host
        .store()
        .get(&arcs::core::VersionId(report.receipt_version_id.clone()))
        .unwrap()
        .unwrap();
    let entry = &report.entries[0];
    assert_eq!(report.estimates.len(), 1);
    assert_eq!(
        report.estimates[0].scope,
        format!("task:{}", entry.context_id)
    );
    // The test peer returns a response without token or cost measurements.
    assert_eq!(
        receipt["estimates"][0]["coverage"],
        serde_json::json!({"samples":1,"context_tokens":0,"wall_clock_ms":1,"cost_micros":0,"legacy_samples":0})
    );
    assert_eq!(
        receipt["estimates"][0],
        serde_json::to_value(&report.estimates[0]).unwrap()
    );
    let scope =
        arcs::runtime::resources::ResourceScope::runtime_task("parallel-test", entry.task_sequence);
    let measurement = host
        .store()
        .current(
            &scope.subject(),
            &arcs::core::SchemaId(arcs::runtime::resources::SCHEMA.into()),
        )
        .unwrap()
        .expect("task measurement");
    assert_eq!(
        artifact.provenance.unwrap().parents,
        vec![entry.context_version.clone(), measurement.version_id.0],
    );
    host.shutdown().unwrap();
}

#[test]
fn a_failed_task_is_reported_as_blocked_while_the_instance_keeps_serving() {
    let fixture = Fixture::new();
    fixture.peer("company", "fail", false);
    fixture.route("company", "company");
    fixture.peer("personal", "normal", false);
    fixture.route("personal", "personal");
    let (mut host, mut runtime) = fixture.open();
    until(&mut host, &mut runtime, |runtime| {
        let report = runtime.report(0).unwrap();
        report.failed_jobs == 1 && report.ready_for_review == 1
    });

    // Der Fehler einer Tätigkeit ist kein Ausfall der Instanz: Die Sicht
    // bleibt verfügbar und benennt den blockierten Stand.
    let mut command = personal("stand");
    command.permissions = vec![arcs::runtime::work_context::PERMISSION_READ_ALL.into()];
    let report = status(&mut runtime, &mut host, command);
    assert_eq!(report.entries.len(), 2);
    let blocked = report
        .entries
        .iter()
        .find(|entry| entry.route_id == "company")
        .expect("the failed activity is reported");
    assert_eq!(blocked.status.as_str(), "blocked");
    assert_eq!(blocked.state, "failed");
    assert_eq!(blocked.detail.as_deref(), Some("the activity failed"));

    // Die zweite Tätigkeit derselben Instanz ist davon unberührt.
    let own = report
        .entries
        .iter()
        .find(|entry| entry.route_id == "personal")
        .expect("the personal activity is reported");
    assert_eq!(own.status.as_str(), "open_decision");

    // Ein fehlgeschlagener Auftrag wird nicht stillschweigend wiederholt.
    assert_eq!(fixture.count("company", "attempts"), 1);
    assert_eq!(runtime.report(0).unwrap().pending_jobs, 0);
    host.shutdown().unwrap();
}

#[test]
fn cli_releases_only_the_requested_status_while_the_runtime_owns_its_journal() {
    let fixture = Fixture::new();
    fixture.peer("company", "gate", false);
    fixture.route("company", "company");
    fixture.peer("personal", "normal", false);
    fixture.route("personal", "personal");
    let (mut host, mut runtime) = fixture.open();
    until(&mut host, &mut runtime, |runtime| {
        fixture.started("company") && runtime.report(0).unwrap().ready_for_review == 1
    });

    let cli = |request, with_runtime| {
        fixture.write("status.json", serde_json::to_value(request).unwrap());
        let mut cli = std::process::Command::new(env!("CARGO_BIN_EXE_arcs-host"));
        cli.current_dir(&fixture.directory)
            .args(["--config", "host.json"]);
        if with_runtime {
            cli.args(["--runtime", "runtime.json"]);
        }
        let output = cli
            .args(["--status-command", "status.json"])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let response: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(response.as_object().unwrap().len(), 1);
        response["status"].clone()
    };

    let guest = cli(foreign("stand"), true);
    assert_eq!(guest["entries"], serde_json::json!([]));
    assert_eq!(guest["estimates"], serde_json::json!([]));
    let own = cli(personal("stand"), false);
    assert_eq!(own["entries"].as_array().unwrap().len(), 1);
    assert_eq!(own["entries"][0]["route_id"], "personal");
    assert_eq!(fixture.count("company", "attempts"), 1);

    fixture.release("company");
    until(&mut host, &mut runtime, |runtime| {
        runtime.report(0).unwrap().ready_for_review == 2
    });
    host.shutdown().unwrap();
    drop(runtime);
    drop(host);

    // Während einer Adapterwartung sind die gespeicherten Arbeitsstände
    // weiterhin über die gebündelten Verträge lesbar.
    let mut config = fixture.read("host.json");
    config["adapters"][0]["program"] = "uninstalled-adapter".into();
    config["schemas"][0] = "unavailable-adapter-schema.json".into();
    fixture.write("host.json", config);
    assert!(Host::open(fixture.directory.join("host.json")).is_err());
    let reopened = cli(personal("stand"), true);
    assert_eq!(reopened["entries"], own["entries"]);
    assert_ne!(reopened["receipt_version_id"], own["receipt_version_id"]);
}
