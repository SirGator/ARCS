"""Verify two real status CLI calls against the live Core and worker CPU clocks."""
import json
import sqlite3
import subprocess
import time

from context_scaling import read, write


def prepare_status(directory):
    for recipient, role, capabilities in [("operator", "background", ["example.solver/solution.propose"]),
                                          ("guest", "guest", [])]:
        write(directory / f"{recipient}.json", dict(requester=recipient, role_id=role, capabilities=capabilities,
                                                   permissions=[], max_classification="internal", purpose="status",
                                                   limit=1))


def query_status(directory, binaries, deadline):
    requests = {}
    for recipient in ("operator", "guest"):
        command = [binaries / "arcs-host", "--config", "host.json", "--status-command", f"{recipient}.json"]
        timeout = max(0, deadline - time.monotonic())
        start = time.monotonic_ns()
        process = subprocess.run(command, cwd=directory, check=True, stdout=subprocess.PIPE, timeout=timeout)
        stop = time.monotonic_ns()
        response = json.loads(process.stdout)
        if set(response) != {"status"}:
            raise RuntimeError(f"unexpected {recipient} CLI envelope")
        requests[recipient] = (start, stop, response["status"])
    return requests


def check_release(db, query, report, waiting_task):
    recipient = query["requester"]
    receipt_id = report["receipt_version_id"]
    row = db.execute("SELECT artifact_json FROM artifact_versions WHERE version_id=?", (receipt_id,)).fetchone()
    if row is None:
        raise RuntimeError(f"missing {recipient} release receipt")
    receipt = json.loads(row[0])
    entries, estimates = report["entries"], report["estimates"]
    response_fields = {key: query[key] for key in ("requester", "purpose", "max_classification")}
    receipt_fields = {key: value for key, value in query.items() if key != "limit"}
    if (report != dict(response_fields, receipt_version_id=receipt_id, entries=entries, estimates=estimates)
            or receipt["schema_id"] not in ("arcs.information_release.v1", "arcs.information_release.v2")
            or receipt["payload"] != dict(receipt_fields, entries=entries, estimates=estimates)):
        raise RuntimeError(f"unexpected {recipient} report or persisted receipt")

    parents = receipt["provenance"].get("parents", [])
    result = dict(visible_entries=len(entries), visible_estimates=len(estimates), receipt_parents=len(parents))
    if recipient == "guest":
        if entries != [] or estimates != [] or parents != []:
            raise RuntimeError("guest status disclosed work")
    else:
        seq, context = waiting_task
        if (len(entries) != 1 or entries[0]["task_sequence"] != seq or entries[0]["context_id"] != context
                or entries[0]["route_id"] != "background" or entries[0]["state"] != "ready_for_review"
                or entries[0]["status"] != "open_decision" or entries[0]["context_version"] not in parents
                or [e["scope"] for e in estimates] != [f"task:{context}"]):
            raise RuntimeError("operator status did not release the requested waiting task and its estimate")
        if receipt["schema_id"] == "arcs.information_release.v2":
            # Each fresh background task used the example reasoner once. It reports no tokens or price.
            expected = dict(samples=1, legacy_samples=0, context_tokens=0, cost_micros=0, wall_clock_ms=1)
            if estimates[0].get("coverage") != expected:
                raise RuntimeError("operator status did not preserve the background solver's measurement coverage")
        result.update(task_sequence=seq, context_id=context, status=entries[0]["status"])
    return result


def cli_load(recipient, start, stop, traces, samples):
    full = sum(t["start_ns"] <= start < stop <= t["stop_ns"] for t in traces)
    # Only clock samples taken wholly inside the CLI call can witness solver CPU progress in it.
    cpu_ns = []
    for series in samples:
        inside = [cpu for before, cpu, after in series if start <= before <= after <= stop]
        cpu_ns.append(inside[-1] - inside[0] if inside else 0)
    active = sum(delta > 0 for delta in cpu_ns)
    if full != len(traces) or active == 0:
        raise RuntimeError(f"{recipient} CLI window is insufficient to demonstrate solver load "
                           f"({full}/{len(traces)} fully contain it, {active} with CPU progress); "
                           "increase --base or repeat the run")
    return dict(cli_start_ns=start, cli_stop_ns=stop, cli_latency_ms=round((stop - start) / 1e6, 3),
                fully_containing_solvers=full, solvers_with_cpu_progress=active,
                solver_cpu_within_cli_ns_by_lane=cpu_ns)


def check_status(directory, requests, waiting_task, traces, markers):
    samples = [read(marker.with_suffix(".samples")) for marker in markers]
    metrics = {}
    uri = (directory / "core.sqlite").as_uri() + "?mode=ro"
    with sqlite3.connect(uri, uri=True) as db:
        for recipient, (start, stop, report) in requests.items():
            query = read(directory / f"{recipient}.json")
            release = check_release(db, query, report, waiting_task)
            metrics[recipient] = dict(release, **cli_load(recipient, start, stop, traces, samples))
    return metrics
