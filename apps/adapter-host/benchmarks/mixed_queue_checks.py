"""Read-only checks on input offers, admitted tasks, physical calls and committed solver results."""
from collections import Counter
from contextlib import contextmanager, closing
import json
from pathlib import Path
import sqlite3
import time

from parallel_solver_scaling import totient

TASK = "arcs.task.mixed_queue.v1"
CANDIDATE = "arcs.solution_candidate.mixed_queue.v1"
PRIORITY = {"background": 0, "interactive": 3}
ACTIVE = {"pending", "running", "awaiting_approval"}


def require(condition, detail):
    if not condition:
        raise RuntimeError(f"mixed-queue evidence: {detail}")


def live_read(deadline, probe, *args):
    """Retry a whole read-only observation after transient SQLite contention."""
    delay = .002
    if time.monotonic() >= deadline:
        raise TimeoutError("deadline expired before live SQLite observation")
    while True:
        try:
            result = probe(*args)
        except sqlite3.OperationalError as error:
            code = getattr(error, "sqlite_errorcode", None)
            # Extended result codes retain the primary code in the low eight bits.
            if code is None or (code & 0xff) not in (sqlite3.SQLITE_BUSY, sqlite3.SQLITE_LOCKED):
                raise
            left = deadline - time.monotonic()
            if left > 0:
                time.sleep(min(delay, left))
            if time.monotonic() >= deadline:
                raise TimeoutError("live SQLite observation stayed locked until its deadline") from error
            delay = min(delay * 2, .025)
        else:
            if time.monotonic() >= deadline:
                raise TimeoutError("deadline expired during live SQLite observation")
            return result


@contextmanager
def databases(directory, sources=False, *, timeout=5.0):
    """Read the real runtime journal and the immutable input versions that identified its jobs."""
    def uri(filename):
        return (Path(directory) / filename).resolve().as_uri() + "?mode=ro"

    with closing(sqlite3.connect(uri("runtime.sqlite"), uri=True, timeout=timeout)) as db:
        db.execute("ATTACH DATABASE ? AS core", (uri("core.sqlite"),))
        if sources:
            for kind in PRIORITY:
                db.execute(f"ATTACH DATABASE ? AS {kind}", (uri(f"{kind}-input.sqlite"),))
        db.row_factory = sqlite3.Row
        db.execute("PRAGMA query_only=ON")
        db.execute("BEGIN")
        yield db


def jobs(db):
    result = {}
    for row in db.execute("""
        SELECT j.sequence,j.route_id,j.input_version,j.state,j.result_json,p.priority,
               a.schema_id,a.artifact_json
        FROM runtime_jobs j LEFT JOIN runtime_job_priorities p ON p.sequence=j.sequence
        LEFT JOIN core.artifact_versions a ON a.version_id=j.input_version
    """):
        require(row["schema_id"] == TASK and row["route_id"] in PRIORITY,
                f"unexpected input or route on task {row['sequence']}")
        artifact = json.loads(row["artifact_json"])
        payload = artifact["payload"]
        job_id = payload["job_id"]
        require(job_id not in result, f"duplicate admitted job {job_id}")
        require(artifact["created_by"]["id"] == f"mixed.input.{row['route_id']}",
                f"route and source differ for job {job_id}")
        result[job_id] = (row, payload["n"])
    return result


def queue_snapshot(directory):
    """Read only membership and state during timing; verify full receipts after the run."""
    with databases(directory, timeout=0) as db:
        states = {}
        for key, state in db.execute("""
            SELECT json_extract(a.artifact_json, '$.payload.job_id'),j.state
            FROM runtime_jobs j LEFT JOIN core.artifact_versions a ON a.version_id=j.input_version
        """):
            require(type(key) is int and key not in states, "missing or duplicate job ID in journal census")
            states[key] = state
        return states


def source_events(db, expected):
    offers = {}
    for kind in PRIORITY:
        for record in db.execute(f"SELECT message,ack FROM {kind}.events ORDER BY sequence"):
            message = json.loads(record["message"])
            payload = message["payload"]
            key = payload["job_id"]
            require(key not in offers and expected.get(key) == (kind, payload["n"])
                    and message["capability_id"] == "task.submit", f"unexpected source event {key}")
            offers[key] = (kind, record["ack"])
    require(offers.keys() == expected.keys(), "offered jobs do not match the workload")
    return offers


def core_artifacts(db, schema):
    return {row[0]: json.loads(row[1]) for row in db.execute(
        "SELECT version_id,artifact_json FROM core.artifact_versions WHERE schema_id=?", (schema,))}


def capacity_evidence(directory, expected_so_far, capacity):
    """Call while the initial peer gate is closed, after the two sources have received their burst."""
    directory = Path(directory)
    runtime = json.loads((directory / "runtime.json").read_text())
    require(runtime["max_pending_jobs"] == capacity and runtime["max_concurrent_reasoning"] == 1,
            "supplied capacity or single solver limit differs from runtime configuration")
    with databases(directory, sources=True, timeout=0) as db:
        admitted = jobs(db)
        states = Counter(row["state"] for row, _ in admitted.values())
        occupied = sum(states[state] for state in ACTIVE)
        require(not db.execute("SELECT 1 FROM runtime_job_reservations LIMIT 1").fetchone(),
                "unexpected plan capacity reservation in one-slot-per-job fixture")
        require(occupied == capacity, f"observed {occupied} occupied admission slots, expected {capacity}")
        offers = source_events(db, expected_so_far)
        committed = {a["payload"]["job_id"] for a in core_artifacts(db, TASK).values()}

    # A leading unacknowledged message may already be in flight. These FIFO sources can only
    # poll their first unacknowledged event; later unacknowledged, uncommitted events are unread.
    unread = {}
    for kind in PRIORITY:
        not_acked = [key for key, value in offers.items() if value == (kind, 0)]
        unread[kind] = [key for key in not_acked[1:] if key not in committed and key not in admitted]
    require(any(unread.values()), "no queued input behind a FIFO head remained unread")
    require(not (directory / "dispatch.gate").exists(), "gate opened during capacity measurement")
    admissions = list((directory / "peer").glob("*.admitted.json"))
    require(len(admissions) == 1 and not list((directory / "peer").glob("*.result.json")),
            "expected one gated physical invocation before any reply")
    return dict(capacity=capacity, occupied_slots=occupied, journal_states=dict(states),
                physical_invocations=1, unread_behind_fifo_head=unread)


def contention_evidence(observations, traces, expected):
    """Each counted completion had an opposite-class job already admitted and still awaiting its call."""
    first_seen = {}
    for observed_ns, snapshot in observations:
        for key, state in snapshot.items():
            if state in ACTIVE:
                first_seen[key] = min(first_seen.get(key, observed_ns), observed_ns)

    counts = {kind: [] for kind in PRIORITY}
    for completed, trace in traces.items():
        kind = expected[completed][0]
        # A gate holder admitted before its competitors cannot witness a scheduler
        # choice under competition, even if its computation starts later.
        witness = next((other for other, at in first_seen.items()
                        if expected[other][0] != kind and at <= trace["admitted_ns"]
                        and traces[other]["admitted_ns"] >= trace["stop_ns"]), None)
        if witness is not None:
            counts[kind].append({"completed": completed, "waiting": witness})
    return counts


def verify_results(directory, expected, policy="weighted"):
    directory = Path(directory)
    require(policy in ("equal", "weighted"), "unknown scheduler policy")
    peer = directory / "peer"
    attempts = [json.loads(line) for line in (peer / "attempts.jsonl").read_text().splitlines()]
    require(Counter(a["job_id"] for a in attempts) == Counter(expected.keys()),
            "physical invocation count or identity mismatch")
    for field in ("request_id", "invocation_id"):
        require(len({attempt[field] for attempt in attempts}) == len(attempts), f"duplicate {field} across jobs")
    receipts = {a["job_id"]: a for a in attempts}
    for suffix in ("admitted", "result"):
        require({p.name for p in peer.glob(f"*.{suffix}.json")} ==
                {f"{key}.{suffix}.json" for key in expected}, f"missing or extra physical {suffix} markers")

    traces = {}
    with databases(directory, sources=True) as db:
        require(all(ack == 1 for _, ack in source_events(db, expected).values()), "unacknowledged inputs")
        queue = jobs(db)
        require(queue.keys() == expected.keys(), "job admission mismatch")
        inputs = core_artifacts(db, TASK)
        requests = core_artifacts(db, "arcs.reasoning_request.v2")
        results = core_artifacts(db, "arcs.reasoning_result.v2")
        candidates = core_artifacts(db, CANDIDATE)
        for versions, name in [(inputs, "input"), (requests, "request"), (results, "result"), (candidates, "candidate")]:
            require(len(versions) == len(expected), f"unexpected number of committed {name} artifacts")
        for key, (kind, n) in expected.items():
            row, input_n = queue[key]
            require(row["state"] == "ready_for_review" and row["route_id"] == kind and input_n == n
                    and row["priority"] == (PRIORITY[kind] if policy == "weighted" else 0),
                    f"job {key} has wrong input, task state or priority")
            done = json.loads(row["result_json"])
            input_version = row["input_version"]
            require((done["sequence"], done["route_id"], done["input_version_id"], done["reasoning_status"])
                    == (row["sequence"], kind, input_version, "solved"), f"unexpected completion {key}")
            request = requests.pop(done["request_version_id"])["payload"]["invocation"]
            response = results.pop(done["result_version_id"])["payload"]["response"]
            candidate_version, = done["candidate_version_ids"]
            saved = candidates.pop(candidate_version)
            meta = json.loads((peer / f"{key}.admitted.json").read_text())
            physical = json.loads((peer / f"{key}.result.json").read_text())
            require(meta == receipts[key] and meta["n"] == n and meta["input_version_id"] == input_version,
                    f"peer admission mismatch for job {key}")
            require(all(request[k] == response[k] == meta[k] for k in ("request_id", "invocation_id"))
                    and request["capability"] == {"adapter_id": "mixed.cpu", "capability_id": "solution.propose"}
                    and [part["version_id"] for part in request["context"]] == [input_version]
                    and response["status"] == "solved", f"dispatch identity mismatch for job {key}")
            answer = {"job_id": key, "n": n, "totient": totient(n)}
            proposal, = response["candidates"]
            require(proposal["payload"] == saved["payload"] == answer and proposal["schema_id"] == CANDIDATE
                    and proposal["referenced_versions"] == [input_version] and not proposal["required_capabilities"],
                    f"invalid computed candidate for job {key}")
            linked = {tuple(edge) for edge in db.execute(
                "SELECT relation_kind,to_version_id FROM core.artifact_relations WHERE from_version_id=?",
                (candidate_version,))}
            require(saved["created_by"]["id"] == "mixed.cpu" and
                    {("supported_by", input_version), ("generated_by", done["request_version_id"]),
                     ("derived_from", done["result_version_id"])} <= linked,
                    f"candidate provenance mismatch for job {key}")
            trace = response["trace"]
            details = trace["details"]
            require(trace["method"] == "solver" and trace["iterations"] == n and
                    (details["job_id"], details["n"], details["pid"]) == (key, n, meta["pid"]),
                    f"solver trace identity mismatch for job {key}")
            times = {field: details[field] for field in ("admitted_ns", "start_ns", "stop_ns", "cpu_ns")}
            require(physical == dict(meta, **{k: times[k] for k in ("start_ns", "stop_ns", "cpu_ns")},
                                     totient=answer["totient"])
                    and times["admitted_ns"] == meta["admitted_ns"]
                    and 0 < times["admitted_ns"] <= times["start_ns"] < times["stop_ns"] and times["cpu_ns"] > 0,
                    f"invalid physical execution trace for job {key}")
            traces[key] = times
        meters = db.execute("""
            SELECT a.artifact_json FROM core.current_artifacts c
            JOIN core.artifact_versions a ON a.version_id=c.version_id
            WHERE c.schema_id='arcs.resource_usage.v2'
        """)
        usage = [json.loads(row[0])["payload"] for row in meters]
        require(Counter((s["scope"]["kind"], s["model_calls"]) for s in usage) ==
                Counter({("service", len(expected)): 1, ("task", 1): len(expected)}),
                "service and task meters disagree with physical invocations")
    ordered = sorted(traces.values(), key=lambda t: t["admitted_ns"])
    require(all(a["stop_ns"] <= b["admitted_ns"] for a, b in zip(ordered, ordered[1:])),
            "solver calls overlapped on the single lane")
    return traces


def verify_restart(before, after, restart_ns):
    """Earlier executions stay identical and new work has a fresh physical call after restart."""
    require(before.keys() < after.keys() and all(after[key] == trace for key, trace in before.items()),
            "restart replayed, changed or lost an earlier execution")
    require(all(after[key]["admitted_ns"] >= restart_ns for key in after.keys() - before.keys()),
            "new execution predates restart")
