"""Single-threaded stdio adapter for the parallel CPU benchmark."""
import json
import math
import os
from pathlib import Path
import sys
import time

TASK = "arcs.task.totient.v1"
CANDIDATE = "arcs.solution_candidate.totient.v1"


def solve(invocation, ready, gate, sample_cpu):
    item = next(i for i in invocation["context"] if i["schema_id"] == TASK)
    n = item["payload"]["base"] + invocation["constraints"]["offset"]
    if not 1 <= n <= invocation["budget"]["max_iterations"]:
        raise ValueError("totient exceeds iteration budget")
    # Exclusive creation detects any replay of this intentionally single-shot workload.
    with ready.with_suffix(".json").open("x") as metadata:
        json.dump({"invocation_id": invocation["invocation_id"], "pid": os.getpid()}, metadata)
    ready.touch(exist_ok=False)
    deadline = time.monotonic() + invocation["budget"]["max_runtime_ms"] / 1000
    while not gate.exists():
        if time.monotonic() > deadline:
            raise TimeoutError("timed out at solver admission barrier")
        time.sleep(0.002)

    start = time.monotonic_ns()
    cpu_start = time.process_time_ns()
    if sample_cpu:
        count, samples = 0, []
        block = 2048
        for first in range(1, n + 1, block):
            count += sum(math.gcd(i, n) == 1 for i in range(first, min(first + block, n + 1)))
            if first == 1:
                ready.with_suffix(".computing").touch(exist_ok=False)
            # Bracket the process clock so its reading can be placed inside a remote CLI window.
            samples.append((time.monotonic_ns(), time.process_time_ns(), time.monotonic_ns()))
    else:
        count = sum(math.gcd(i, n) == 1 for i in range(1, n + 1))
    cpu_ns = time.process_time_ns() - cpu_start
    stop = time.monotonic_ns()
    if sample_cpu:
        with ready.with_suffix(".samples").open("x") as output:
            json.dump(samples, output)
    return {
        "type": "reasoning_result_v2",
        "response": {
            "invocation_id": invocation["invocation_id"], "request_id": invocation["request_id"],
            "status": "solved", "candidates": [{
                "schema_id": CANDIDATE, "required_capabilities": [],
                "referenced_versions": [item["version_id"]], "payload": {"n": n, "totient": count},
            }],
            "trace": {"method": "solver", "implementation": "benchmark-gcd-enumeration", "version": "1",
                      "iterations": n, "output_tokens": None, "details": {
                          "pid": os.getpid(), "start_ns": start, "stop_ns": stop, "cpu_ns": cpu_ns,
                      }},
        },
    }


def main():
    adapter_id, marker, barrier = sys.argv[1:4]
    sample_cpu = sys.argv[4:] == ["--sample-cpu"]
    for line in sys.stdin:
        packet = json.loads(line)
        message = packet["message"]
        if message["type"] == "hello":
            reply = {"type": "manifest", "manifest": {
                "protocol_version": 1, "adapter_id": adapter_id, "adapter_version": "1",
                "capabilities": [{"id": "solution.propose", "required_permissions": ["reason.compute"],
                                  "contract": {"kind": "reason", "emits": [CANDIDATE]}}],
            }}
        elif message["type"] == "reason_v2":
            reply = solve(message["invocation"], Path(marker), Path(barrier), sample_cpu)
        elif message["type"] == "shutdown":
            reply = {"type": "bye"}
        else:
            raise ValueError(f"unexpected message: {message['type']}")
        print(json.dumps({"protocol_version": 1, "request_id": packet["request_id"],
                          "message": reply}), flush=True)
        if message["type"] == "shutdown":
            return


if __name__ == "__main__":
    main()
