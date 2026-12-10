#!/usr/bin/env python3
"""Compare review-waiting CPU work contexts in one host and in independent hosts.

Build with cargo build --locked --workspace --bins, then run this script.
Each JSON line describes one measured topology. Times include observation of
the monitor snapshot. The status timer includes the CLI and its stored receipt.
--interactive-jobs adds distinct inputs on the same single reasoning lane.
"""
import argparse
from collections import Counter
from contextlib import contextmanager
import json
import math
import os
from pathlib import Path
import queue
import signal
import sqlite3
import subprocess
import sys
import tempfile
import threading
import time

ROOT = Path(__file__).resolve().parents[3]
CONFIG = ROOT / "apps/adapter-host/config/scheduled"


def read(path):
    return json.loads(path.read_text(encoding="utf-8"))


def write(path, value):
    path.write_text(json.dumps(value), encoding="utf-8")


def configure(directory, task_numbers, binaries, pending_slots):
    directory.mkdir()
    host = read(CONFIG / "host.json")
    host["database"] = "core.sqlite"
    host["schemas"] = [str((CONFIG / path).resolve()) for path in host["schemas"]]
    for adapter in host["adapters"]:
        adapter["program"] = str(binaries / Path(adapter["program"]).name)
        adapter["profile"] = str((CONFIG / adapter["profile"]).resolve())
        adapter["grant_file"] = str((CONFIG / adapter["grant_file"]).resolve())
        adapter["args"][0]["path"] = Path(adapter["args"][0]["path"]).name
    profile = read(CONFIG / "../roles/input-profile.json")
    event = profile["events"][0]
    profile["events"] = [dict(event, id=f"seed-{n}", subject=f"seed-{n}",
                              reference=f"task:seed-{n}") for n in task_numbers]
    write(directory / "input.json", profile)
    host["adapters"][0]["profile"] = "input.json"
    write(directory / "host.json", host)

    runtime = read(CONFIG / "runtime.json")
    background = dict(runtime["routes"][0], id="background")
    interactive = dict(background, id="interactive",
                       source=runtime["routes"][2]["activation"]["source"])
    runtime.update(routes=[background, interactive], journal="runtime.sqlite",
                   max_concurrent_reasoning=1, max_pending_jobs=pending_slots,
                   interval_ms=10)
    write(directory / "runtime.json", runtime)
    write(directory / "status.json", {
        "requester": "benchmark", "role_id": "interactive",
        "capabilities": ["example.solver/solution.propose"],
        "purpose": "status", "max_classification": "internal", "limit": 1,
    })


class Monitor:
    def __init__(self, directory, binaries):
        self.directory = directory
        self.stop_file = directory / "stop"
        self.stop_file.unlink(missing_ok=True)
        self.process = subprocess.Popen(
            [binaries / "arcs-host", "--config", "host.json", "--runtime", "runtime.json",
             "--monitor", "--stop-file", self.stop_file],
            cwd=directory, stdout=subprocess.PIPE, text=True, stdin=subprocess.DEVNULL,
            start_new_session=(os.name == "posix"))
        self.events = queue.Queue()
        self.reader = threading.Thread(target=self._read, daemon=True)
        self.reader.start()

    def _read(self):
        try:
            with self.process.stdout as out:
                for line in out:
                    self.events.put((time.monotonic(), json.loads(line)))
        except (ValueError, OSError) as exc:
            self.events.put((time.monotonic(), {"event": "error", "message": str(exc)}))
        finally:
            self.events.put((time.monotonic(), {"event": "eof"}))

    def settled(self, count, deadline, since=0):
        """The barrier is reached only once each expected Core context exists."""
        while True:
            try:
                at, event = self.events.get(timeout=max(0, deadline - time.monotonic()))
            except queue.Empty:
                raise RuntimeError(f"{self.directory.name}: timed out awaiting {count} contexts") from None
            if event["event"] in ("eof", "error"):
                raise RuntimeError(f"{self.directory.name}: monitor stopped: {event}")
            if event["event"] != "snapshot" or at < since:
                continue
            if event["runtime"]["failed_jobs"]:
                raise RuntimeError(f"{self.directory.name}: failed task")
            if event["runtime"]["ready_for_review"] == count:
                contexts = event["work_contexts"]
                if len(contexts) != count or any(c["state"] != "ready_for_review" for c in contexts):
                    raise RuntimeError("journal and Core work context counts disagree")
                return at, event


@contextmanager
def monitors(directories, binaries):
    group = []
    try:
        for directory in directories:
            group.append(Monitor(directory, binaries))
        yield group
    finally:
        original_error = sys.exc_info()[1]
        problems = []
        for host in group:
            try:
                host.stop_file.touch()
            except OSError as exc:
                problems.append(str(exc))
        for host in group:
            try:
                code = host.process.wait(timeout=10)
            except subprocess.TimeoutExpired:
                code = None
            if code != 0:
                problems.append(f"{host.directory.name} exited with {code}" if code is not None
                                else f"{host.directory.name} timed out during shutdown")
                try:
                    if os.name == "posix":
                        os.killpg(host.process.pid, signal.SIGKILL)
                    elif code is None:
                        host.process.kill()
                except ProcessLookupError:
                    pass
                host.process.wait()
        if problems:
            message = "host cleanup: " + ", ".join(problems)
            if original_error is None:
                raise RuntimeError(message)
            print(message, file=sys.stderr)


def pss_snapshot(group):
    """Linux PSS over the live hosts and their descendants."""
    return process_pss_snapshot([host.process.pid for host in group])


def process_pss_snapshot(roots):
    """Sample each process in the named trees once."""
    if sys.platform != "linux":
        return {"kib": None, "processes": None, "unavailable": "requires Linux procfs"}

    def process_tree():
        pending = list(roots)
        seen = set()
        while pending:
            pid = pending.pop()
            if pid in seen:
                continue
            seen.add(pid)
            for task in Path(f"/proc/{pid}/task").iterdir():
                pending.extend(map(int, (task / "children").read_text().split()))
        return seen

    try:
        pids = process_tree()
        total = 0
        for pid in pids:
            rows = Path(f"/proc/{pid}/smaps_rollup").read_text().splitlines()
            total += int(next(row.split()[1] for row in rows if row.startswith("Pss:")))
        if pids != process_tree():
            return {"kib": None, "processes": None, "unavailable": "process tree changed"}
    except (OSError, StopIteration, ValueError) as exc:
        return {"kib": None, "processes": None, "unavailable": type(exc).__name__}
    return {"kib": total, "processes": len(pids)}


def interactive_events(directory, count):
    template_path = CONFIG / "wake-event.json"
    template = read(template_path)
    if count == 1:
        return [(template_path, template)]
    events = []
    for index in range(count):
        key = f"interactive-{index}"
        offset = 10 * index
        source = template["payload"]
        payload = {"values": [n + offset for n in source["values"]],
                   "target": source["target"] + offset}
        event = dict(template, id=key, subject=key, reference=f"event:{key}", payload=payload)
        path = directory / f"{key}.json"
        write(path, event)
        events.append((path, event))
    return events


def task_key(task):
    return tuple(task["values"]), task["target"]


def verify_work(directories, snapshots, expected, interactive=()):
    invocations = 0
    calls = 0
    for directory, snapshot in zip(directories, snapshots):
        expected_inputs = Counter(task_key(e["payload"]) for e in read(directory / "input.json")["events"])
        if directory == directories[0]:
            expected_inputs.update(task_key(e["payload"]) for _, e in interactive)
        solved_inputs = Counter()
        with sqlite3.connect(f"{(directory / 'solver.sqlite').as_uri()}?mode=ro", uri=True) as db:
            for inputs, response in db.execute("SELECT input, response FROM invocations"):
                task = next(item["payload"] for item in json.loads(inputs)["context"]
                            if item["schema_id"] == "arcs.task.nearest.v1")
                best = min(task["values"], key=lambda n: abs(n - task["target"]))
                result = json.loads(response)
                if result["status"] != "solved" or result["candidates"][0]["payload"]["value"] != best:
                    raise RuntimeError("solver returned an incorrect result")
                solved_inputs[task_key(task)] += 1
                invocations += 1
        if solved_inputs != expected_inputs:
            raise RuntimeError(f"{directory.name}: solved inputs differ from submitted jobs")
        service_calls = sum(item["model_calls"] for item in snapshot["resource_usages"]
                            if item["kind"] == "service")
        if service_calls != sum(solved_inputs.values()):
            raise RuntimeError(f"{directory.name}: service usage differs from solver invocations")
        calls += service_calls
    completed = sum(event["runtime"]["ready_for_review"] for event in snapshots)
    if (calls, invocations, completed) != (expected,) * 3:
        raise RuntimeError(f"expected {expected} each, got {calls=}, {invocations=}, {completed=}")
    return {"dispatches": calls, "solver_invocations": invocations, "ready_for_review": completed}


def ms(delta):
    return round(delta * 1000, 3)


def measure(size, layout, binaries, timeout, jobs):
    with tempfile.TemporaryDirectory(prefix="arcs-context-scaling-") as tmp:
        batches = [range(size)] if layout == "shared" else [[n] for n in range(size)]
        directories = [Path(tmp) / f"host-{i}" for i in range(len(batches))]
        for directory, batch in zip(directories, batches):
            configure(directory, batch, binaries, max(len(batch) + 1, jobs))
        with monitors(directories, binaries) as group:
            deadline = time.monotonic() + timeout
            warm = [host.settled(len(batch), deadline)[1] for host, batch in zip(group, batches)]
            before = verify_work(directories, warm, size)
            original_ids = [{c["context_id"] for c in event["work_contexts"]} for event in warm]

        restart = time.monotonic()
        with monitors(directories, binaries) as group:
            deadline = restart + timeout
            resumed = [host.settled(len(batch), deadline) for host, batch in zip(group, batches)]
            ready_ms = ms(max(at for at, _ in resumed) - restart)
            snapshots = [event for _, event in resumed]
            restored_ids = [{c["context_id"] for c in event["work_contexts"]} for event in snapshots]
            if original_ids != restored_ids:
                raise RuntimeError("restart changed work context identities")
            restored = verify_work(directories, snapshots, size)
            memory = pss_snapshot(group)
            owner = directories[0]
            interactive = interactive_events(owner, jobs)
            start = time.monotonic()
            deadline = start + timeout
            for path, _ in interactive:
                subprocess.run([binaries / "arcs-json-input", "--enqueue", CONFIG / "wake-profile.json",
                                owner / "wake.sqlite", path],
                               check=True, stdout=subprocess.DEVNULL,
                               timeout=max(0, deadline - time.monotonic()))
            at, snapshots[0] = group[0].settled(len(batches[0]) + jobs, deadline)
            active_seconds = at - start
            interactive_contexts = [c for c in snapshots[0]["work_contexts"] if c["route_id"] == "interactive"]
            if len({c["context_id"] for c in interactive_contexts}) != jobs:
                raise RuntimeError("interactive jobs did not reach review in distinct contexts")
            first_job = min(interactive_contexts, key=lambda c: c["task_sequence"])
            for i in range(1, len(group)):
                _, snapshots[i] = group[i].settled(len(batches[i]), start + timeout, since=start)
            after = verify_work(directories, snapshots, size + jobs, interactive)
            start = time.monotonic()
            status = subprocess.run(
                [binaries / "arcs-host", "--config", "host.json", "--status-command", "status.json"],
                cwd=owner, check=True, stdout=subprocess.PIPE, timeout=timeout)
            status_ms = ms(time.monotonic() - start)
            entries = json.loads(status.stdout)["status"]["entries"]
            if [entry["context_id"] for entry in entries] != [first_job["context_id"]]:
                raise RuntimeError("status did not identify the interactive task")
    result = dict(layout=layout, hosts=len(batches), review_waiting=size,
                  setup_work=before, resumed_work=restored, final_work=after,
                  restart_to_all_review_ms=ready_ms, review_waiting_pss=memory, status_cli_ms=status_ms)
    if jobs == 1:
        result["enqueue_to_interactive_review_ms"] = ms(active_seconds)
    else:
        result.update(interactive_jobs=jobs, enqueue_to_batch_review_ms=ms(active_seconds),
                      interactive_jobs_per_second=round(jobs / active_seconds, 3))
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--sizes", nargs="+", type=int, default=[1, 2, 4])
    parser.add_argument("--interactive-jobs", type=int, default=1,
                        help="foreground jobs on one lane; each size plus this count must be at most 50")
    parser.add_argument("--repeats", type=int, default=1)
    parser.add_argument("--bin-dir", type=Path, default=ROOT / "target/debug")
    parser.add_argument("--timeout", type=float, default=30, help="seconds per workload phase")
    args = parser.parse_args()
    if any(n < 1 or n > 32 for n in args.sizes) or args.repeats < 1:
        parser.error("sizes must be 1..32 and repeats must be positive")
    if not math.isfinite(args.timeout) or args.timeout <= 0:
        parser.error("--timeout must be finite and positive")
    if args.interactive_jobs < 1 or any(n + args.interactive_jobs > 50 for n in args.sizes):
        parser.error("--interactive-jobs must be positive and size + jobs must fit the 50-context monitor")
    binaries = args.bin_dir.resolve()
    for name in ("arcs-host", "arcs-json-input", "arcs-example-reasoner"):
        if not (binaries / name).is_file():
            parser.error(f"missing {binaries / name}; build with cargo build --locked --workspace --bins")
    for run in range(args.repeats):
        order = ["shared", "isolated"] if run % 2 == 0 else ["isolated", "shared"]
        for n in args.sizes:
            for layout in order:
                print(json.dumps({"repeat": run + 1, **measure(n, layout, binaries, args.timeout, args.interactive_jobs)}), flush=True)


if __name__ == "__main__":
    main()
