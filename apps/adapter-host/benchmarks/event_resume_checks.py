"""Read-only evidence for selective resumption of persisted event-waiting tasks."""
from contextlib import closing
import json
from pathlib import Path
import sqlite3

from event_resume_fixture import CAPABILITY, CATEGORIES, SIGNAL_ADAPTER, SIGNAL_SCHEMA, signal_label, signal_subject
from mixed_queue_checks import TASK, databases, require, verify_results


def progress(directory):
    """Count current jobs, open waits and the original control signal in one read transaction."""
    with databases(directory, timeout=0) as db:
        jobs = db.execute("""
            SELECT COUNT(*) AS rows,
                   COUNT(*) FILTER (WHERE state='ready_for_review' AND route_id='interactive') AS interactive_review,
                   COUNT(*) FILTER (WHERE state='ready_for_review' AND route_id='background') AS background_review,
                   COUNT(*) FILTER (WHERE state IN ('failed','blocked','rejected','budget_exhausted','cancelled')) AS failed,
                   (SELECT MIN(sequence) FROM core.artifact_versions
                    WHERE schema_id=? AND subject=?) AS control_sequence
            FROM runtime_jobs
        """, (SIGNAL_SCHEMA, signal_subject("unmatched"))).fetchone()
        waits = db.execute("""
            SELECT COUNT(*) AS waiting,
                   COUNT(*) FILTER (WHERE s.event_cursor >= ?) AS scanned_control
            FROM runtime_job_schedules s JOIN runtime_jobs j ON j.sequence=s.sequence
            WHERE s.released_at IS NULL AND j.state='pending'
        """, (jobs["control_sequence"],)).fetchone()
    return dict(rows=jobs["rows"], waiting=waits["waiting"], scanned_control=waits["scanned_control"],
                interactive_review=jobs["interactive_review"], background_review=jobs["background_review"],
                failed=jobs["failed"])


def check_input(row, artifact, schema, adapter, subject, label, payload):
    """Match the immutable artifact to the Core's real JSON-input delivery receipt."""
    message = dict(capability_id=CAPABILITY, external_subject=label, external_reference=label, payload=payload)
    require(artifact["schema_id"] == schema and artifact["version_id"] == row["version_id"]
            and artifact["created_by"] == {"actor_type": "adapter", "id": adapter}
            and row["subject"] == artifact["subject"] == subject and artifact["payload"] == payload,
            f"unexpected input identity for {label}")
    require(row["receipt_key"] is not None
            and json.loads(row["receipt_key"]) == ["input.message", adapter, label]
            and json.loads(row["input_json"]) == [schema, message],
            f"missing or incorrect ingress receipt for {label}")


def read_wait_state(directory, expected):
    """Return currently admitted jobs and committed signals; absent signals have no dictionary entry."""
    schedules, event_sequences, event_versions = {}, {}, {}
    with databases(directory, timeout=0) as db:
        # Start with a join across journal and Core. Every query uses the same read transaction.
        for r in db.execute("""
            SELECT j.sequence,j.route_id,j.input_version,j.source_sequence,j.state,
                   s.revision,s.activation_json,s.accepted_at,s.not_before,s.event_adapter,
                   s.event_cursor,s.released_at,s.wake_event_version,
                   a.sequence AS commit_sequence,a.version_id,a.artifact_json,a.subject,
                   i.receipt_key,i.input_json
            FROM runtime_jobs j
            LEFT JOIN runtime_job_schedules s ON s.sequence=j.sequence
            LEFT JOIN core.artifact_versions a ON a.version_id=j.input_version
            LEFT JOIN core.ingress_receipts i ON i.version_id=a.version_id
        """):
            require(r["artifact_json"] is not None and r["revision"] == 0,
                    f"missing input or unexpected schedule revision for task {r['sequence']}")
            artifact = json.loads(r["artifact_json"])
            job = artifact["payload"].get("job_id")
            kind = r["route_id"]
            require(type(job) is int and job in expected and job not in schedules and expected[job][0] == kind,
                    f"unexpected or duplicate job {job} on route {kind}")
            adapter, label = f"mixed.input.{kind}", f"job-{job}"
            subject = f"input:{len(adapter)}:{adapter}:{len(CAPABILITY)}:{CAPABILITY}:{len(label)}:{label}"
            check_input(r, artifact, TASK, adapter, subject, label, {"job_id": job, "n": expected[job][1]})
            require(r["source_sequence"] == r["commit_sequence"] and r["event_cursor"] >= r["source_sequence"]
                    and r["not_before"] is None and r["event_adapter"] == SIGNAL_ADAPTER,
                    f"unexpected input cursor or timer on job {job}")
            require(json.loads(r["activation_json"]) == dict(kind="on_event",
                    source=dict(adapter_id=SIGNAL_ADAPTER, capability_id=CAPABILITY),
                    schema_id=SIGNAL_SCHEMA, subject=signal_subject(kind)),
                    f"job {job} has the wrong event subscription")
            schedules[job] = {field: r[field] for field in ("sequence", "input_version", "revision", "accepted_at",
                              "event_cursor", "released_at", "wake_event_version", "state")}
            schedules[job]["category"] = kind

        for r in db.execute("""
            SELECT a.sequence,a.version_id,a.subject,a.artifact_json,i.receipt_key,i.input_json
            FROM core.artifact_versions a LEFT JOIN core.ingress_receipts i ON i.version_id=a.version_id
            WHERE a.schema_id=?
        """, (SIGNAL_SCHEMA,)):
            signal = json.loads(r["artifact_json"])
            kind = signal["payload"].get("category")
            require(kind in CATEGORIES and kind not in event_versions, f"unexpected or duplicate signal {kind}")
            check_input(r, signal, SIGNAL_SCHEMA, SIGNAL_ADAPTER, signal_subject(kind), signal_label(kind),
                        {"category": kind})
            event_sequences[kind] = r["sequence"]
            event_versions[kind] = r["version_id"]

    for job, schedule in schedules.items():
        kind = schedule["category"]
        if schedule["released_at"] is None:
            require(schedule["wake_event_version"] is None and schedule["state"] == "pending",
                    f"job {job} progressed without a wake event")
        else:
            require(kind in event_versions and schedule["wake_event_version"] == event_versions[kind]
                    and schedule["event_cursor"] == event_sequences[kind]
                    and schedule["state"] in ("pending", "running", "ready_for_review"),
                    f"job {job} was not released by its own signal")
    return dict(jobs=schedules, event_sequences=event_sequences, event_versions=event_versions)


def check_final(directory, expected, initial, signals):
    """Revalidate original waiting checkpoints, three acknowledged signals and each external solver result."""
    final = read_wait_state(directory, expected)
    require(initial["jobs"].keys() == final["jobs"].keys() == expected.keys(), "waiting job identities changed")
    require(set(signals) == set(CATEGORIES) and dict(signals) == final["event_versions"],
            "missing or changed wake signal version")
    for job, previous in initial["jobs"].items():
        current = final["jobs"][job]
        identity = ("sequence", "category", "input_version", "revision", "accepted_at")
        require(all(previous[key] == current[key] for key in identity)
                and previous["released_at"] is None and previous["wake_event_version"] is None
                and previous["state"] == "pending" and current["state"] == "ready_for_review"
                and current["event_cursor"] > previous["event_cursor"]
                and current["wake_event_version"] == signals[expected[job][0]],
                f"task {job} lost or replaced its original waiting checkpoint")
    uri = (Path(directory) / "signal-input.sqlite").resolve().as_uri() + "?mode=ro"
    with closing(sqlite3.connect(uri, uri=True)) as db:
        rows = list(db.execute("SELECT id,message,ack FROM events ORDER BY sequence"))
    require(len(rows) == len(CATEGORIES), "unexpected number of external wake offers")
    for kind in CATEGORIES:
        label = signal_label(kind)
        offered = [json.loads(message) for key, message, ack in rows if key == label and ack == 1]
        require(offered == [dict(capability_id=CAPABILITY, external_subject=label, external_reference=label,
                                 payload={"category": kind})], f"missing acknowledged external signal {kind}")
    return verify_results(directory, expected)
