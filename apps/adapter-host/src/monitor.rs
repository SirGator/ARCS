//! Local JSON Lines status and optional operator control for the running host.
mod control;
pub use control::MonitorControl;
use std::io::Write;
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

use arcs::core::Artifact;
use serde_json::{Value, json};

use crate::task_runtime::{RuntimeConfig, TaskRuntime};
use crate::{Host, HostError};

fn emit(writer: &mut impl Write, value: Value) -> Result<(), String> {
    serde_json::to_writer(&mut *writer, &value).map_err(|e| e.to_string())?;
    writer.write_all(b"\n").map_err(|e| e.to_string())?;
    writer.flush().map_err(|e| e.to_string())
}
fn fail(error: HostError) -> String {
    error.to_string()
}
fn summary(artifact: Artifact) -> Value {
    json!({"version_id":artifact.version_id,"schema_id":artifact.schema_id,
        "producer_id":artifact.created_by.id,"created_at":artifact.created_at})
}

/// Stop wird zwischen den begrenzten Host-Runden und während der Pausen
/// geprüft. Laufende Adapterdialoge behalten ihre bisherigen Deadlines.
pub fn run(
    host: Host,
    runtime: Option<RuntimeConfig>,
    stop_file: &Path,
    max_ticks: Option<u64>,
    writer: &mut impl Write,
) -> Result<(), String> {
    run_with_control(host, runtime, stop_file, max_ticks, None, writer)
}

pub fn run_with_control(
    mut host: Host,
    runtime: Option<RuntimeConfig>,
    stop_file: &Path,
    max_ticks: Option<u64>,
    control: Option<&MonitorControl>,
    writer: &mut impl Write,
) -> Result<(), String> {
    if control.is_some() && runtime.is_none() {
        return Err("monitor control requires a task runtime".into());
    }
    let interval = runtime
        .as_ref()
        .map(|config| config.interval_ms)
        .unwrap_or(250);
    let mut runtime = runtime
        .map(|config| TaskRuntime::open(&host, config))
        .transpose()
        .map_err(fail)?;
    let started = Instant::now();
    let mut input_contracts = Vec::new();
    for capability in host.capabilities(arcs::adapters::AdapterRole::Input) {
        let (adapter, descriptor) = host
            .registry()
            .authorized_capability(&capability.adapter_id, &capability.capability_id)
            .map_err(|error| format!("{error:?}"))?;
        for schema_id in descriptor.contract.emitted_schemas() {
            let schema = host
                .schemas()
                .get(schema_id)
                .ok_or("missing input schema")?;
            input_contracts.push(json!({"capability":capability,"schema":schema.document,
                "max_payload_bytes":adapter.grant().max_payload_bytes,
                "max_external_reference_bytes":adapter.grant().max_external_reference_bytes}));
        }
    }
    let mut ready = json!({"event":"ready","catalog":host.adapter_catalog(),"has_runtime":runtime.is_some(),"input_contracts":input_contracts});
    if let Some(control) = control {
        ready["control"] = control.description();
    }
    emit(writer, ready)?;
    let outcome = (|| {
        if runtime.is_none() && !stop_file.exists() {
            host.run_configured_operations().map_err(fail)?;
        }
        let (mut ticks, mut cursor) = (
            0,
            host.store()
                .latest_sequence()
                .map_err(|error| format!("{error:?}"))?
                .saturating_sub(20),
        );
        let mut last_snapshot = Instant::now()
            .checked_sub(Duration::from_secs(1))
            .unwrap_or_else(Instant::now);
        while !stop_file.exists() && max_ticks.is_none_or(|max| ticks < max) {
            let controlled = match (control, runtime.as_mut()) {
                (Some(control), Some(runtime)) => {
                    control.apply_pending(&mut host, runtime, writer)?
                }
                _ => false,
            };
            if stop_file.exists() {
                break;
            }
            let completed = if let Some(runtime) = &mut runtime {
                runtime
                    .tick(&mut host)
                    .map_err(fail)?
                    .ready_for_review
                    .len()
            } else {
                host.poll_reconnections().map_err(fail)?;
                host.poll_event_tick().map_err(fail)?;
                0
            };
            ticks += 1;
            if last_snapshot.elapsed() >= Duration::from_secs(1)
                || controlled
                || completed > 0
                || max_ticks == Some(ticks)
            {
                snapshot(&host, runtime.as_ref(), ticks, &mut cursor, started, writer)?;
                last_snapshot = Instant::now();
            }
            let until = Instant::now() + Duration::from_millis(interval);
            while Instant::now() < until && !stop_file.exists() {
                thread::sleep(
                    until
                        .saturating_duration_since(Instant::now())
                        .min(Duration::from_millis(25)),
                );
            }
        }
        snapshot(&host, runtime.as_ref(), ticks, &mut cursor, started, writer)?;
        Ok(())
    })();
    // Der letzte Herzschlag belegt die geordnete Beendigung der Instanz.
    let stopped = match runtime.as_mut() {
        Some(runtime) => runtime.stop_liveness(&host).map_err(fail),
        None => Ok(()),
    };
    let shutdown = host.shutdown().map_err(fail);
    match outcome.and(stopped).and(shutdown) {
        Ok(()) => emit(writer, json!({"event":"stopped"})),
        Err(error) => {
            let _ = emit(writer, json!({"event":"error","message":error}));
            Err(error)
        }
    }
}
fn snapshot(
    host: &Host,
    runtime: Option<&TaskRuntime>,
    ticks: u64,
    cursor: &mut u64,
    started: Instant,
    writer: &mut impl Write,
) -> Result<(), String> {
    let report = host.report().map_err(fail)?;
    let page = host
        .store()
        .committed_page_after(*cursor, 50)
        .map_err(|e| format!("{e:?}"))?;
    let mut recent = Vec::new();
    for event in page {
        *cursor = event.sequence;
        recent.push(summary(event.artifact));
    }
    let reconnects = host.adapter_reconnections().map_err(fail)?;
    let adapters=report.adapters.into_iter().map(|adapter|json!({"adapter_id":adapter.adapter_id,
        "observations_received":adapter.observations_received,"observations_committed":adapter.observations_committed,
        "requests":adapter.requests.len(),"transforms":adapter.transforms.len(),"ingress_error":adapter.ingress_error})).collect::<Vec<_>>();
    let reservations = runtime
        .map(|runtime| runtime.exclusive_resources(host))
        .transpose()
        .map_err(fail)?
        .unwrap_or_default();
    let resource_release_reviews = runtime
        .map(|runtime| runtime.resource_release_reviews(host, &reservations))
        .transpose()
        .map_err(fail)?
        .unwrap_or_default();
    let selections = runtime
        .map(|runtime| runtime.reasoner_selections(host))
        .transpose()
        .map_err(fail)?
        .unwrap_or_default();
    let recoveries = runtime
        .map(|runtime| runtime.reasoning_recoveries(host))
        .transpose()
        .map_err(fail)?
        .unwrap_or_default();
    // Arbeitskontexte zeigen den Stand aller laufenden Tätigkeiten. Der
    // Bericht enthält nur Zustand und Bindungen, keine Nutzdaten.
    let work_contexts = runtime
        .map(|runtime| runtime.work_contexts(host))
        .transpose()
        .map_err(fail)?
        .unwrap_or_default();
    // Der Verbrauch je Taetigkeit und fuer den gemeinsam genutzten Dienst macht
    // sichtbar, dass Parallelitaet nicht kostenlos ist.
    let resource_usages = runtime
        .map(|runtime| runtime.resource_usages(host))
        .transpose()
        .map_err(fail)?
        .unwrap_or_default();
    // Der Herzschlag belegt, dass die Instanz lebt. Der Bericht nennt nur
    // Zustand und Zaehlwerte der Instanz.
    let liveness = runtime
        .map(|runtime| runtime.liveness_report(host))
        .transpose()
        .map_err(fail)?;
    let runtime = runtime
        .map(|runtime| runtime.report(ticks))
        .transpose()
        .map_err(fail)?;
    let mut runtime = runtime
        .map(|report| serde_json::to_value(report).map_err(|error| error.to_string()))
        .transpose()?;
    if let Some(goals) = runtime
        .as_mut()
        .and_then(|value| value.get_mut("goals"))
        .and_then(Value::as_array_mut)
    {
        for goal in goals {
            let version = arcs::core::VersionId(
                goal["input_version_id"]
                    .as_str()
                    .ok_or("missing goal input version")?
                    .into(),
            );
            let input = host
                .store()
                .get(&version)
                .map_err(|error| format!("{error:?}"))?
                .ok_or("missing goal input")?;
            goal["input_source"] =
                json!({"adapter_id":input.created_by.id,"reference":input.source.reference});
        }
    }
    emit(
        writer,
        json!({"event":"snapshot","ticks":ticks,"uptime_ms":started.elapsed().as_millis(),
        "stored_artifacts":report.stored_artifacts,"world_revision":report.world_revision,"liveness":liveness,
        "adapters":adapters,"runtime":runtime,"recent_artifacts":recent,"resource_pools":report.resource_pools,"request_workers":report.request_workers,"transform_workers":report.transform_workers,"execution_workers":host.execution_workers(),"output_workers":host.output_worker_ids(),"ingress_dialogs":host.ingress_status(),"controller_closures":host.controller_closures(),"resource_reservations":reservations,"resource_release_reviews":resource_release_reviews,"reasoner_selections":selections,"reasoning_recoveries":recoveries,"work_contexts":work_contexts,"resource_usages":resource_usages,"adapter_reconnections":reconnects}),
    )
}
