#!/usr/bin/env python3
"""Compare N active CPU solvers and N contexts awaiting review in one or N ARCS hosts.

Build the binaries for context_scaling.py. Example:
python3 apps/adapter-host/benchmarks/parallel_solver_scaling.py --lanes 2 4 --bin-dir target/release
"""
import argparse
import json
import math
from pathlib import Path
import sqlite3
import subprocess
import sys
import tempfile
import time

sys.dont_write_bytecode = True
from context_scaling import CONFIG, ROOT, configure, monitors, ms, process_pss_snapshot, pss_snapshot, read, write
from status_under_load import check_status, prepare_status, query_status
from totient_solver import CANDIDATE, TASK

SOLVER = Path(__file__).with_name("totient_solver.py").resolve()
BUDGET_MS = 60_000


def schema(identifier, fields):
    return {"$id": identifier, "type": "object", "required": fields, "additionalProperties": False,
            "properties": {field: {"type": "integer", "minimum": 1} for field in fields}}


def prepare(directory, lanes, binaries, base, gate, status_under_load):
    configure(directory, lanes, binaries, 2 * len(lanes))
    host = read(directory / "host.json")
    runtime = read(directory / "runtime.json")
    route = runtime["routes"].pop()  # The scheduled fixture's second input drives the measured wave.
    for name, doc in [("totient-task", schema(TASK, ["base"])),
                      ("totient-candidate", schema(CANDIDATE, ["n", "totient"]))]:
        write(directory / f"{name}.json", doc)
        host["schemas"].append(f"{name}.json")
    wake = next(a for a in host["adapters"] if a["args"][0]["path"] == "wake.sqlite")
    profile = read(Path(wake["profile"]))
    profile["schema_id"] = TASK
    write(directory / "offer-profile.json", profile)
    wake["profile"] = "offer-profile.json"
    write(directory / "offer.json", {"id": "wave", "subject": "wave", "reference": "wave",
                                     "payload": {"base": base}})
    grant = read(CONFIG / "../roles/solver-grant.json")
    for lane in lanes:
        adapter_id = f"cpu-{lane}"
        budget = dict(route["budget"], max_iterations=base + lane, max_runtime_ms=BUDGET_MS)
        grant["adapter_id"] = adapter_id
        grant["reasoning_limits_v2"]["resources"] = budget
        write(directory / f"{adapter_id}-grant.json", grant)
        host["adapters"].append({
            "program": sys.executable, "timeout_ms": BUDGET_MS,
            "args": ["-B", {"path": str(SOLVER)}, adapter_id, str(directory / f"{adapter_id}.ready"),
                     str(gate)] + (["--sample-cpu"] if status_under_load else []),
            "grant_file": f"{adapter_id}-grant.json",
        })
        runtime["routes"].append(dict(route, id=adapter_id, input_schema_id=TASK,
                                      target_schema_id=CANDIDATE, payload_fields=["base"],
                                      objective="Count integers from 1 through n coprime to n",
                                      reasoner={"adapter_id": adapter_id, "capability_id": "solution.propose"},
                                      constraints={"offset": lane}, budget=budget))
    runtime["max_concurrent_reasoning"] = len(lanes)
    write(directory / "runtime.json", runtime)
    write(directory / "host.json", host)


def totient(n):
    """Independent oracle via the prime factorization."""
    value, remaining, factor = n, n, 2
    while factor * factor <= remaining:
        if remaining % factor == 0:
            value -= value // factor
            while remaining % factor == 0:
                remaining //= factor
        factor += 1
    return value - value // remaining if remaining > 1 else value


def results(directory, lanes, base, snapshot):
    service_calls = sum(u["model_calls"] for u in snapshot["resource_usages"] if u["kind"] == "service")
    if service_calls != 2 * len(lanes):
        raise RuntimeError("unexpected background and active dispatch count")
    contexts = {c["route_id"]: c for c in snapshot["work_contexts"] if c["route_id"] != "background"}
    if set(contexts) != {f"cpu-{lane}" for lane in lanes}:
        raise RuntimeError("unexpected active task identities")
    traces = []
    uri = (directory / "core.sqlite").as_uri() + "?mode=ro"
    with sqlite3.connect(uri, uri=True) as db:
        for lane in lanes:
            route = f"cpu-{lane}"
            operation, = contexts[route]["operations"]
            row = db.execute("SELECT artifact_json FROM artifact_versions WHERE version_id=?",
                             (operation["version_id"],)).fetchone()
            response = json.loads(row[0])["payload"]["response"]
            candidate, = response["candidates"]
            n = base + lane
            admitted = read(directory / f"{route}.json")
            if (operation["state"] != "succeeded" or response["status"] != "solved"
                    or response["invocation_id"] != admitted["invocation_id"]
                    or response["trace"]["details"]["pid"] != admitted["pid"]
                    or candidate["schema_id"] != CANDIDATE
                    or candidate["payload"] != {"n": n, "totient": totient(n)}
                    or response["trace"]["iterations"] != n):
                raise RuntimeError(f"invalid result for {route}")
            traces.append(dict(lane=lane, n=n, totient=candidate["payload"]["totient"],
                               **response["trace"]["details"]))
    return traces


def wait_for_markers(markers, hosts, deadline, phase):
    while not all(marker.exists() for marker in markers):
        if time.monotonic() >= deadline or any(h.process.poll() is not None for h in hosts):
            raise RuntimeError(f"not all solver processes reached {phase}")
        time.sleep(0.005)


def compare(lane_count, layout, base, binaries, status_under_load=False):
    batches = [range(lane_count)] if layout == "shared" else [[i] for i in range(lane_count)]
    with tempfile.TemporaryDirectory(prefix="arcs-parallel-solver-") as tmp:
        gate = Path(tmp) / "compute"
        directories = [Path(tmp) / f"host-{i}" for i in range(len(batches))]
        markers = []
        for directory, lanes in zip(directories, batches):
            prepare(directory, lanes, binaries, base, gate, status_under_load)
            markers.extend(directory / f"cpu-{lane}.ready" for lane in lanes)
        if status_under_load:
            prepare_status(directories[0])
        with monitors(directories, binaries) as hosts:
            deadline = time.monotonic() + BUDGET_MS / 1000
            waiting_ids = []
            for host, lanes in zip(hosts, batches):
                _, snapshot = host.settled(len(lanes), deadline)
                ids = {(c["task_sequence"], c["context_id"]) for c in snapshot["work_contexts"]
                       if c["route_id"] == "background"}
                if len(ids) != len(lanes):
                    raise RuntimeError("waiting jobs are missing their background work contexts")
                waiting_ids.append(ids)
            waiting_pss = pss_snapshot(hosts)
            offer = time.monotonic()
            deadline = offer + BUDGET_MS / 1000
            for directory in directories:
                subprocess.run([binaries / "arcs-json-input", "--enqueue", "offer-profile.json",
                                "wake.sqlite", "offer.json"], cwd=directory, check=True,
                               stdout=subprocess.DEVNULL, timeout=max(0, deadline - time.monotonic()))
            wait_for_markers(markers, hosts, deadline, "invocation admission")
            admitted = time.monotonic()
            admitted_pss = pss_snapshot(hosts)
            solver_pids = [read(marker.with_suffix(".json"))["pid"] for marker in markers]
            solver_pss = process_pss_snapshot(solver_pids)
            release_ns = time.monotonic_ns()
            gate.touch()
            if status_under_load:
                wait_for_markers([m.with_suffix(".computing") for m in markers], hosts, deadline, "computation")
                requests = query_status(directories[0], binaries, deadline)
            finished = [h.settled(len(lanes) * 2, deadline) for h, lanes in zip(hosts, batches)]
            for ids, (_, snapshot) in zip(waiting_ids, finished):
                after = {(c["task_sequence"], c["context_id"]) for c in snapshot["work_contexts"]
                         if c["route_id"] == "background"}
                if after != ids:
                    raise RuntimeError("the active wave changed background context identities")
            traces = [t for directory, lanes, (_, snapshot) in zip(directories, batches, finished)
                      for t in results(directory, lanes, base, snapshot)]
            review = max(at for at, _ in finished)
            extra = {}
            if status_under_load:
                extra["status_under_load"] = check_status(directories[0], requests, min(waiting_ids[0]), traces, markers)

    start = min(t["start_ns"] for t in traces)
    stop = max(t["stop_ns"] for t in traces)
    span = stop - start
    cpu = sum(t["cpu_ns"] for t in traces)
    if (len({t["pid"] for t in traces}) != lane_count or start < release_ns
            or any(t["cpu_ns"] <= 0 or t["stop_ns"] <= t["start_ns"] for t in traces)):
        raise RuntimeError("invalid solver timing evidence")
    # Process CPU and monotonic wall clocks can differ in rate on longer waves.
    # Subtract at least 1 ms and 2% of each worker's span when inferring a lower bound.
    resolution_ns = math.ceil(time.get_clock_info("process_time").resolution * 2e9)
    margin = sum(max(1_000_000, resolution_ns, math.ceil((t["stop_ns"] - t["start_ns"]) * 0.02))
                 for t in traces)
    if status_under_load:
        extra["cpu_clock_margin_ns"] = margin
    lower_bound = max(1, math.ceil((cpu - margin) / span))
    if lower_bound > lane_count:
        raise RuntimeError(f"reported CPU times exceed the available single-threaded solvers "
                           f"({cpu} ns CPU, {span} ns span, {lane_count} lanes)")
    return dict(layout=layout, hosts=len(batches), solver_lanes=lane_count, review_waiting=lane_count,
                solved=lane_count, offer_to_admission_ms=ms(admitted - offer),
                waiting_topology_pss=waiting_pss, admitted_topology_pss=admitted_pss,
                admitted_solvers_pss=solver_pss, gate_to_all_review_ms=ms(review - release_ns / 1e9),
                solver_span_ms=round(span / 1e6, 3), total_solver_cpu_ms=round(cpu / 1e6, 3),
                cpu_to_wall_ratio=round(cpu / span, 3), peak_parallel_cpu_lower_bound=lower_bound,
                cpu_overlap_demonstrated=lower_bound >= 2, traces=traces, **extra)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--lanes", type=int, nargs="+", default=[2, 4], choices=range(2, 9))
    parser.add_argument("--repeats", type=int, default=1)
    parser.add_argument("--status-under-load", action="store_true",
                        help="measure operator and guest status CLI calls during the solver wave")
    parser.add_argument("--base", type=int, help="first totient input (default 2000000; 8000000 with --status-under-load)")
    parser.add_argument("--bin-dir", type=Path, default=ROOT / "target/debug")
    args = parser.parse_args()
    if args.base is None:
        args.base = 8_000_000 if args.status_under_load else 2_000_000
    if not 100_000 <= args.base <= 10_000_000:
        parser.error("--base must be between 100000 and 10000000")
    if args.repeats < 1:
        parser.error("--repeats must be positive")
    binaries = args.bin_dir.resolve()
    for name in ("arcs-host", "arcs-json-input", "arcs-example-reasoner"):
        if not (binaries / name).is_file():
            parser.error(f"missing executable {binaries / name}")
    for repeat in range(1, args.repeats + 1):
        order = ("shared", "isolated") if repeat % 2 else ("isolated", "shared")
        for lanes in args.lanes:
            for layout in order:
                row = compare(lanes, layout, args.base, binaries, args.status_under_load)
                print(json.dumps({"repeat": repeat, **row}), flush=True)


if __name__ == "__main__":
    main()
