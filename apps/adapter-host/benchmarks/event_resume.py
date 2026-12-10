#!/usr/bin/env python3
"""Reopen a full journal of event-waiting tasks and selectively wake each group."""
import argparse
from contextlib import closing
import hashlib
import json
import math
import os
from pathlib import Path
import sqlite3
import subprocess
import sys
import tempfile
import time

sys.dont_write_bytecode = True
from context_scaling import ROOT, process_pss_snapshot, read
from event_resume_checks import check_final, progress, read_wait_state
from event_resume_fixture import prepare_waiters, send_signal
from mixed_queue import distribution, remaining, running_host
from mixed_queue_checks import live_read


def await_observation(host, deadline, probe, condition):
    while True:
        remaining(deadline)
        if host.poll() is not None:
            raise RuntimeError(f"host stopped during event observation ({host.returncode})")
        observed = live_read(deadline, probe)
        if condition(observed):
            return observed, time.monotonic_ns()
        time.sleep(.01)


def first_ack(directory):
    # This source exists from seeding; an actual acknowledgement also proves the new journal is open.
    uri = (directory / "background-input.sqlite").as_uri() + "?mode=ro"
    with closing(sqlite3.connect(uri, uri=True, timeout=0)) as db:
        return db.execute("SELECT EXISTS(SELECT 1 FROM events WHERE ack=1)").fetchone()[0]


def has_pending_event_index(directory):
    uri = (directory / "runtime.sqlite").as_uri() + "?mode=ro"
    with closing(sqlite3.connect(uri, uri=True)) as db:
        return bool(db.execute("""SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='index'
                                 AND name='runtime_pending_event' AND tbl_name='runtime_jobs')""").fetchone()[0])


def wait_only(snapshot):
    for job in snapshot["jobs"].values():
        if job["state"] != "pending" or job["released_at"] is not None or job["wake_event_version"] is not None:
            raise RuntimeError(f"unexpected release before a matching signal for task {job['sequence']}")


def scanned_control(snapshot):
    wait_only(snapshot)
    control = snapshot["event_sequences"].get("unmatched")
    return control is not None and all(job["event_cursor"] >= control for job in snapshot["jobs"].values())


def wave_complete(snapshot, category):
    signals = snapshot["event_versions"]
    done = True
    for job in snapshot["jobs"].values():
        group = job["category"]
        if category == "interactive" and group == "background":
            if job["state"] != "pending" or job["released_at"] is not None or job["wake_event_version"] is not None:
                raise RuntimeError("interactive signal released a background task")
        else:
            if job["state"] not in ("pending", "running", "ready_for_review"):
                raise RuntimeError(f"unexpected task state {job['state']}")
            if job["released_at"] is not None and (group not in signals or job["wake_event_version"] != signals[group]):
                raise RuntimeError(f"task {job['sequence']} woke on the wrong event")
            done &= job["state"] == "ready_for_review"
    return done


def trial(directory, binaries, count, timeout, *, seed_host=None):
    deadline = time.monotonic() + timeout
    expected = prepare_waiters(directory, binaries, count, deadline=deadline)

    def snapshot():
        return live_read(deadline, read_wait_state, directory, expected)

    def counters():
        counts = progress(directory)
        if counts["failed"] or counts["rows"] > count:
            raise RuntimeError(f"unexpected event workload state: {counts}")
        return counts

    with running_host(directory, binaries, executable=seed_host) as host:
        await_observation(host, deadline, lambda: first_ack(directory), bool)
        await_observation(host, deadline, counters, lambda c: c["waiting"] == count)
        initial = snapshot()
        if initial["jobs"].keys() != expected.keys():
            raise RuntimeError("seeded job IDs differ from the waiting tasks")
        wait_only(initial)
    if initial["event_versions"] or (directory / "peer" / "attempts.jsonl").exists():
        raise RuntimeError("a signal or solver call preceded the restart")
    diagnostics = {}
    if seed_host is not None:
        diagnostics["pending_event_index"] = {"before_restart": has_pending_event_index(directory)}
    send_signal(directory, binaries, "unmatched", timeout=remaining(deadline))
    # All owners are closed. Report logical lengths, including any SQLite sidecars still present.
    storage = {p.name: p.stat().st_size for p in directory.iterdir()
               if p.name.endswith((".sqlite", ".sqlite-wal", ".sqlite-shm", ".sqlite-journal")) and p.is_file()}

    start = time.monotonic_ns()
    waves = {}
    with running_host(directory, binaries) as host:
        _, scanned = await_observation(host, deadline, counters, lambda c: c["scanned_control"] == count)
        controlled = snapshot()
        if (controlled["jobs"].keys() != expected.keys() or not scanned_control(controlled)
                or (directory / "peer" / "attempts.jsonl").exists()):
            raise RuntimeError("the control event lost a task or caused a physical solver call")
        for job, before in initial["jobs"].items():
            after = controlled["jobs"][job]
            if (any(before[field] != after[field] for field in ("sequence", "revision", "input_version", "accepted_at"))
                    or after["event_cursor"] < before["event_cursor"]):
                raise RuntimeError(f"restart changed the durable wait for task {job}")
        memory = process_pss_snapshot([host.pid])
        for category in ("interactive", "background"):
            offered = time.monotonic_ns()
            send_signal(directory, binaries, category, timeout=remaining(deadline))
            _, at = await_observation(host, deadline, counters, lambda c: c[f"{category}_review"] == count // 2)
            finished = snapshot()
            if not wave_complete(finished, category):
                raise RuntimeError(f"incomplete {category} wave after reaching the review barrier")
            waves[category] = dict(offered_ns=offered, all_review_observed_ns=at,
                                   signal_version=finished["event_versions"][category],
                                   signal_sequence=finished["event_sequences"][category])

    if seed_host is not None:
        diagnostics["pending_event_index"]["after_restart"] = has_pending_event_index(directory)
    signals = finished["event_versions"]
    traces = check_final(directory, expected, initial, signals)
    subprocess.run([binaries / "arcs-host", "--config", "host.json", "--runtime", "runtime.json", "--ticks", "2"],
                   cwd=directory, check=True, stdout=subprocess.DEVNULL, timeout=remaining(deadline))
    if check_final(directory, expected, initial, signals) != traces:
        raise RuntimeError("second restart changed a completed physical invocation")
    jobs = []
    for category, wave in waves.items():
        delays = []
        for job, (kind, n) in expected.items():
            if kind != category:
                continue
            trace = traces[job]
            if not (wave["offered_ns"] <= trace["admitted_ns"] <= trace["stop_ns"] <= wave["all_review_observed_ns"]):
                raise RuntimeError(f"invalid order of wake, execution and review for job {job}")
            delays.append(trace["admitted_ns"] - wave["offered_ns"])
            binding = initial["jobs"][job]
            release = finished["jobs"][job]
            receipt = read(directory / "peer" / f"{job}.result.json")
            jobs.append(dict(job_id=job, category=kind, n=n, sequence=binding["sequence"],
                             input_version=binding["input_version"], schedule_revision=binding["revision"],
                             accepted_at_unix_ms=binding["accepted_at"], initial_cursor=binding["event_cursor"],
                             control_scan_cursor=controlled["jobs"][job]["event_cursor"],
                             wake_cursor=release["event_cursor"], wake_event_version=release["wake_event_version"],
                             invocation_id=receipt["invocation_id"], request_id=receipt["request_id"],
                             totient=receipt["totient"], **trace))
        wave["signal_to_peer_ms"] = distribution(delays)
        wave["signal_to_all_review_ms"] = round((wave["all_review_observed_ns"] - wave["offered_ns"]) / 1e6, 3)
    return dict(benchmark="event_resume", waiting_jobs=count, verified_completions=len(traces),
                restart_ns=start, all_scanned_control_ns=scanned,
                restart_to_all_scanned_control_ms=round((scanned - start) / 1e6, 3),
                control_signal_version=signals["unmatched"], control_sequence=controlled["event_sequences"]["unmatched"],
                waiting_topology_pss=memory, closed_sqlite_files_bytes=storage, waves=waves, jobs=jobs, **diagnostics)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin-dir", type=Path, default=ROOT / "target/release")
    parser.add_argument("--seed-host", type=Path, metavar="PATH",
                        help="use this host to create the waiting journal; all adapters and resumed hosts use --bin-dir")
    parser.add_argument("--sizes", type=int, nargs="+", default=[8, 32])
    parser.add_argument("--repeats", type=int, default=1)
    parser.add_argument("--timeout", type=float, default=240, help="seconds per workload, including seeding")
    options = parser.parse_args()
    binaries = options.bin_dir.resolve()
    if (any(n < 2 or n > 100_000 or n % 2 for n in options.sizes) or options.repeats < 1
            or not math.isfinite(options.timeout) or options.timeout <= 0):
        parser.error("use even sizes in 2..100000 and positive repeats and timeout")
    resume_host = binaries / "arcs-host"
    seed_host = options.seed_host.resolve() if options.seed_host is not None else None
    executables = [resume_host, binaries / "arcs-json-input"]
    if seed_host is not None:
        executables.append(seed_host)
    for path in executables:
        if not path.is_file() or not os.access(path, os.X_OK):
            parser.error(f"expected an executable file at {path}")
    host_hashes = {}
    if options.seed_host is not None:
        for field, path in (("seed_host_sha256", seed_host), ("resume_host_sha256", resume_host)):
            digest = hashlib.sha256()
            with path.open("rb") as binary:
                while chunk := binary.read(1 << 20):
                    digest.update(chunk)
            host_hashes[field] = digest.hexdigest()
    for repeat in range(1, options.repeats + 1):
        for count in options.sizes:
            with tempfile.TemporaryDirectory(prefix="arcs-event-resume-") as directory:
                result = trial(Path(directory), binaries, count, options.timeout, seed_host=seed_host)
                print(json.dumps(dict(repeat=repeat, **host_hashes, **result), allow_nan=False, sort_keys=True), flush=True)


if __name__ == "__main__":
    main()
