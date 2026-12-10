"""Two real JSON inputs and one gated, single-threaded CPU solver for the mixed queue benchmark."""
import json
import math
import os
from pathlib import Path
import subprocess
import sys
import time

from context_scaling import CONFIG, read, write
from parallel_solver_scaling import BUDGET_MS, schema

TASK = "arcs.task.mixed_queue.v1"
CANDIDATE = "arcs.solution_candidate.mixed_queue.v1"
PRIORITIES = {"background": 0, "interactive": 3}
MAX_WORK = 10_000_000
SOLVER = "mixed.cpu"


def prepare(directory, binaries, pending_slots, policy="weighted"):
    """Create isolated host state. The first solver waits until dispatch.gate appears."""
    directory = Path(directory).resolve()
    binaries = Path(binaries).resolve()
    if policy not in ("weighted", "equal"):
        raise ValueError("policy must be weighted or equal")
    if not len(PRIORITIES) <= pending_slots <= 100_000:
        raise ValueError("pending_slots must cover both routes and fit the runtime capacity")
    directory.mkdir(exist_ok=True)
    (directory / "peer").mkdir()
    (directory / "offers").mkdir()
    host = read(CONFIG / "host.json")
    host.update(database="core.sqlite", node_id="mixed-queue-host", schemas=["task.json", "candidate.json"],
                adapters=[])
    write(directory / "task.json", schema(TASK, ["job_id", "n"]))
    write(directory / "candidate.json", schema(CANDIDATE, ["job_id", "n", "totient"]))
    runtime = read(CONFIG / "runtime.json")
    template = runtime["routes"][0]
    budget = dict(template["budget"], max_iterations=MAX_WORK, max_runtime_ms=BUDGET_MS)
    runtime.update(runtime_id="mixed-queue", journal="runtime.sqlite", interval_ms=10,
                   max_concurrent_reasoning=1, max_jobs_per_tick=1, max_pending_jobs=pending_slots, routes=[])
    for kind, priority in PRIORITIES.items():
        adapter = f"mixed.input.{kind}"
        profile = f"{kind}-input.json"
        grant = f"{kind}-grant.json"
        write(directory / profile, dict(adapter_id=adapter, capability_id="task.submit", schema_id=TASK, events=[]))
        write(directory / grant, dict(read(CONFIG / "wake-grant.json"), adapter_id=adapter))
        host["adapters"].append(dict(program=str(binaries / "arcs-json-input"), profile=profile,
                                     args=[{"path": f"{kind}-input.sqlite"}], grant_file=grant))
        runtime["routes"].append(dict(template, id=kind, priority=priority if policy == "weighted" else 0,
                                      source=dict(adapter_id=adapter, capability_id="task.submit"),
                                      input_schema_id=TASK, payload_fields=["job_id", "n"],
                                      reasoner=dict(adapter_id=SOLVER, capability_id="solution.propose"),
                                      target_schema_id=CANDIDATE, budget=budget,
                                      objective="Count integers from 1 through n coprime to n"))
    grant = read(CONFIG / "../roles/solver-grant.json")
    grant["adapter_id"] = SOLVER
    grant["reasoning_limits_v2"]["resources"] = budget
    write(directory / "solver-grant.json", grant)
    host["adapters"].append(dict(program=sys.executable, args=["-B", {"path": str(Path(__file__).resolve())},
                                                              "--solver", str(directory)],
                                 grant_file="solver-grant.json", timeout_ms=BUDGET_MS))
    write(directory / "host.json", host)
    write(directory / "runtime.json", runtime)


def enqueue(directory, binaries, job_class, job_id, work, *, timeout=10):
    """Offer one identified job through its production input adapter's CLI."""
    if job_class not in PRIORITIES or job_id < 1 or not 1 <= work <= MAX_WORK:
        raise ValueError("invalid class, job id or totient input")
    directory = Path(directory).resolve()
    label = f"job-{job_id}"
    event = Path("offers") / f"{label}.json"
    with (directory / event).open("x", encoding="utf-8") as output:
        json.dump(dict(id=label, subject=label, reference=label, payload={"job_id": job_id, "n": work}), output)
    subprocess.run([Path(binaries).resolve() / "arcs-json-input", "--enqueue", f"{job_class}-input.json",
                    f"{job_class}-input.sqlite", event], cwd=directory, check=True,
                   stdout=subprocess.DEVNULL, timeout=timeout)


def publish_once(path, record):
    # Readers can inspect a completed marker immediately. Replays cannot replace it.
    temporary = path.with_suffix(f".{os.getpid()}.tmp")
    try:
        with temporary.open("x", encoding="utf-8") as output:
            json.dump(record, output)
        os.link(temporary, path)
    finally:
        temporary.unlink(missing_ok=True)


def solve(invocation, directory):
    item, = (i for i in invocation["context"] if i["schema_id"] == TASK)
    job_id, n = item["payload"]["job_id"], item["payload"]["n"]
    if not 1 <= n <= invocation["budget"]["max_iterations"]:
        raise ValueError("totient exceeds iteration budget")
    peer = directory / "peer"
    metadata = dict(job_id=job_id, n=n, admitted_ns=time.monotonic_ns(), pid=os.getpid(),
                    invocation_id=invocation["invocation_id"], request_id=invocation["request_id"],
                    input_version_id=item["version_id"])
    with (peer / "attempts.jsonl").open("a", encoding="utf-8") as output:
        output.write(json.dumps(metadata) + "\n")
    publish_once(peer / f"{job_id}.admitted.json", metadata)
    gate = peer / f"{job_id}.release" if (directory / "individual.gates").exists() else directory / "dispatch.gate"
    deadline = time.monotonic() + invocation["budget"]["max_runtime_ms"] / 1000
    while not gate.exists():
        if time.monotonic() >= deadline:
            raise TimeoutError("timed out waiting for dispatch.gate")
        time.sleep(0.002)
    start = time.monotonic_ns()
    cpu_start = time.process_time_ns()
    count = sum(math.gcd(i, n) == 1 for i in range(1, n + 1))
    cpu_ns = time.process_time_ns() - cpu_start
    stop = time.monotonic_ns()
    times = dict(start_ns=start, stop_ns=stop, cpu_ns=cpu_ns)
    publish_once(peer / f"{job_id}.result.json", dict(metadata, totient=count, **times))
    return {"type": "reasoning_result_v2", "response": {
        "invocation_id": invocation["invocation_id"], "request_id": invocation["request_id"], "status": "solved",
        "candidates": [{"schema_id": CANDIDATE, "required_capabilities": [], "referenced_versions": [item["version_id"]],
                        "payload": {"job_id": job_id, "n": n, "totient": count}}],
        "trace": {"method": "solver", "implementation": "benchmark-gcd-enumeration", "version": "1",
                  "iterations": n, "output_tokens": None, "details": dict(job_id=job_id, n=n, pid=metadata["pid"],
                                                                         admitted_ns=metadata["admitted_ns"], **times)},
    }}


def run_solver(directory):
    for line in sys.stdin:
        packet = json.loads(line)
        message = packet["message"]
        if message["type"] == "hello":
            reply = {"type": "manifest", "manifest": {
                "protocol_version": 1, "adapter_id": SOLVER, "adapter_version": "1",
                "capabilities": [{"id": "solution.propose", "required_permissions": ["reason.compute"],
                                  "contract": {"kind": "reason", "emits": [CANDIDATE]}}],
            }}
        elif message["type"] == "reason_v2":
            reply = solve(message["invocation"], directory)
        elif message["type"] == "shutdown":
            reply = {"type": "bye"}
        else:
            raise ValueError(f"unexpected message: {message['type']}")
        print(json.dumps({"protocol_version": 1, "request_id": packet["request_id"], "message": reply}), flush=True)
        if message["type"] == "shutdown":
            break


if __name__ == "__main__":
    if len(sys.argv) != 3 or sys.argv[1] != "--solver":
        raise SystemExit("usage: mixed_queue_fixture.py --solver HOST_DIRECTORY")
    run_solver(Path(sys.argv[2]))
