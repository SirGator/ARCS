#!/usr/bin/env python3
"""Check physical 8:1 scheduling on one CPU solver after both classes are demonstrably runnable.

Run against independently built release binaries with --bin-dir. By default an acceptance
failure exits nonzero after emitting the traces. --observe-only preserves the same measurements.
"""
import argparse
from contextlib import closing
from itertools import groupby
import json
from pathlib import Path
import sqlite3
import sys
import tempfile
import time

sys.dont_write_bytecode = True
from context_scaling import ROOT, read
from mixed_queue import Observer, remaining, running_host, wait_for_first_call
from mixed_queue_checks import databases, jobs, live_read, verify_results
from mixed_queue_fixture import MAX_WORK, enqueue, prepare

MAX_HIGH_BYPASSES = 8


def wait_until(process, deadline, condition):
    while not condition():
        remaining(deadline)
        if process.poll() is not None:
            raise RuntimeError(f"host exited before the admission barrier ({process.returncode})")
        time.sleep(.005)


def offer(directory, binaries, expected, kinds, work, deadline):
    cohort = set()
    for kind in kinds:
        job = len(expected) + 1
        n = work + job
        enqueue(directory, binaries, kind, job, n, timeout=remaining(deadline))
        expected[job] = kind, n
        cohort.add(job)
    return cohort


def gated_census(directory, process, deadline, expected, cohort):
    """The gate-holder owns the only lane. Each other live task can run as soon as the lane frees."""
    peer = directory / "peer"

    def settled():
        with databases(directory, timeout=0) as db:
            tasks = jobs(db)
            bound = {row["sequence"]: row["request_id"] for row in db.execute(
                "SELECT sequence,request_id FROM runtime_reasoning_requests WHERE abandoned=0")}
        if set(tasks) != set(expected):
            return False
        waiting = {job for job, (row, _) in tasks.items() if row["state"] in ("pending", "running")}
        if not cohort <= waiting:
            raise RuntimeError("an offered cohort member completed while the gate was closed")
        admissions = {int(p.name.split(".")[0]) for p in peer.glob("*.admitted.json")}
        results = {int(p.name.split(".")[0]) for p in peer.glob("*.result.json")}
        holders = admissions - results
        if not holders:
            return False
        if len(holders) != 1 or cohort & admissions:
            raise RuntimeError("a waiting cohort used the solver before the census")
        holder, = holders
        # A binding is written by a real scheduler turn immediately before host admission.
        # Pending input rows alone do not prove that the job has requested this solver.
        bindings = {}
        for job in waiting - admissions:
            row, _ = tasks[job]
            sequence = row["sequence"]
            if sequence in bound:
                bindings[job] = dict(sequence=sequence, request_id=bound[sequence],
                                     input_version_id=row["input_version"])
        if not cohort <= bindings.keys():
            return False
        observed = time.monotonic_ns()
        return dict(observed_ns=observed, holder=holder, waiting=sorted(waiting - admissions),
                    bound_waiters=bindings)

    while True:
        remaining(deadline)
        if process.poll() is not None:
            raise RuntimeError(f"host exited before the admission census ({process.returncode})")
        evidence = live_read(deadline, settled)
        if evidence:
            break
        time.sleep(.005)
    counts = {kind: sum(expected[job][0] == kind for job in evidence["waiting"])
              for kind in ("background", "interactive")}
    if counts["background"] < 1 or counts["interactive"] <= MAX_HIGH_BYPASSES:
        raise RuntimeError(f"insufficient admitted competition: {counts}")
    evidence["waiting_by_class"] = counts
    return evidence


def read_class_clock(db):
    with closing(db.execute("""SELECT l.selections,l.cursor,h.selections FROM runtime_dispatch_classes l,
                               runtime_dispatch_classes h WHERE l.priority=0 AND h.priority=3""")) as cursor:
        return cursor.fetchone()


def release_calls(directory, process, deadline, census, count, expected, released):
    """Release each real call just after a bound background competitor's ordinary turn finished."""
    peer = directory / "peer"
    gates = []
    uri = (directory / "runtime.sqlite").as_uri() + "?mode=ro"
    with closing(sqlite3.connect(uri, uri=True, timeout=0)) as db:
        def clock():
            return live_read(deadline, read_class_clock, db)

        while len(released) < count:
            wait_until(process, deadline, lambda: any(int(p.name.split(".")[0]) not in released
                                                       for p in peer.glob("*.admitted.json")))
            admitted = {int(p.name.split(".")[0]) for p in peer.glob("*.admitted.json")}
            holder, = admitted - released
            waiting = census["bound_waiters"].keys() - admitted
            low = {census["bound_waiters"][job]["sequence"]: job for job in waiting if expected[job][0] == "background"}
            high = any(expected[job][0] == "interactive" for job in waiting)
            gate = dict(holder=holder)
            if low and high:
                before, _, _ = clock()
                while True:
                    remaining(deadline)
                    if process.poll() is not None:
                        raise RuntimeError(f"host stopped while a solver was gated ({process.returncode})")
                    selections, cursor, high_selections = clock()
                    if selections > before and cursor in low:
                        gate.update(blocked_background=low[cursor], background_selections=selections,
                                    high_selections_at_observation=high_selections)
                        # The next class-3 selection proves the preceding lower-class turn has returned.
                        wait_until(process, deadline, lambda: clock()[2] > high_selections)
                        gate["high_selections_before_release"] = clock()[2]
                        break
                    time.sleep(.002)
            gate["release_ns"] = time.monotonic_ns()
            (peer / f"{holder}.release").touch()
            gates.append(gate)
            released.add(holder)
    census["release_ns"] = gates[0]["release_ns"]
    census["releases"] = gates


def evaluate(census, end_ns, traces, expected, directory):
    proven = set(census["bound_waiters"])
    low = {job for job in proven if expected[job][0] == "background"}
    high = proven - low
    holder = traces[census["holder"]]
    if not (holder["admitted_ns"] <= census["observed_ns"] <= census["release_ns"] <= holder["start_ns"]):
        raise RuntimeError("the supposed holding call had already started before gate release")
    for gate in census["releases"]:
        actual = traces[gate["holder"]]
        if not actual["admitted_ns"] <= gate["release_ns"] <= actual["start_ns"]:
            raise RuntimeError("per-job gate did not hold until the recorded release")
        if "blocked_background" in gate and traces[gate["blocked_background"]]["admitted_ns"] <= gate["release_ns"]:
            raise RuntimeError("background waiter had already started before gate release")
    for job, binding in census["bound_waiters"].items():
        receipt = read(directory / "peer" / f"{job}.admitted.json")
        if (traces[job]["admitted_ns"] <= census["observed_ns"] or
                any(receipt[key] != binding[key] for key in ("request_id", "input_version_id"))):
            raise RuntimeError(f"peer did not subsequently receive bound request for job {job}")
    admissions = sorted((t["admitted_ns"], job) for job, t in traces.items()
                        if census["release_ns"] <= t["admitted_ns"] < end_ns)
    longest, run, competing = [], [], []
    for _, job in admissions:
        kind = expected[job][0]
        if low and high:
            competing.append(dict(job=job, job_class=kind, waiting_low=min(low), waiting_high=min(high)))
        if kind == "interactive":
            if low:
                run.append(job)
                if len(run) > len(longest):
                    longest = run.copy()
            high.discard(job)
        else:
            run = []
            low.discard(job)
    if not longest:
        witness = None
    else:
        last = traces[longest[-1]]["admitted_ns"]
        witness = next(job for job in sorted(proven)
                       if expected[job][0] == "background" and traces[job]["admitted_ns"] > last)
    low_wins = sum(e["job_class"] == "background" for e in competing)
    high_wins = len(competing) - low_wins
    return dict(census=census, physical_admissions=[job for _, job in admissions],
                max_consecutive_high_while_low_waited=len(longest),
                longest_bypass=dict(high_jobs=longest, already_waiting_background_job=witness),
                background_admissions_under_competition=low_wins,
                interactive_admissions_under_competition=high_wins,
                high_bound_met=len(longest) <= MAX_HIGH_BYPASSES,
                background_served_under_competition=low_wins > 0,
                priority_visible=high_wins > low_wins and len(longest) >= 2)


def whole_run_bypass(censuses, traces, expected):
    """A later census does not restart the wait for the same bound background request."""
    first_seen = {}
    for census in sorted(censuses, key=lambda c: c["observed_ns"]):
        for job, binding in census["bound_waiters"].items():
            if expected[job][0] == "background":
                first_seen.setdefault(job, (census["observed_ns"], binding))
    admissions = sorted((trace["admitted_ns"], job) for job, trace in traces.items())
    longest = []
    witness = None
    for background, (since, binding) in first_seen.items():
        own_admission = traces[background]["admitted_ns"]
        while_waiting = (job for at, job in admissions if since <= at < own_admission)
        # Every actual background start separates two high runs, including another task's start.
        for kind, group in groupby(while_waiting, key=lambda job: expected[job][0]):
            if kind == "interactive":
                high = list(group)
                if len(high) > len(longest):
                    longest = high
                    witness = dict(job_id=background, first_bound_observed_ns=since, **binding)
    return dict(checked_background_jobs=len(first_seen), max_consecutive_high_while_low_waited=len(longest),
                high_jobs=longest, already_waiting_background=witness,
                high_bound_met=len(longest) <= MAX_HIGH_BYPASSES)


def trial(directory, options):
    width = options.interactive + options.background
    cap = 1 + width * 2
    prepare(directory, options.bin_dir, cap, policy="weighted")
    deadline = time.monotonic() + options.timeout
    expected = {}
    kinds = ["background"] * options.background + ["interactive"] * options.interactive
    offer(directory, options.bin_dir, expected, ["background"], options.work, deadline)
    (directory / "individual.gates").touch()
    released = set()
    with running_host(directory, options.bin_dir) as host:
        try:
            wait_for_first_call(directory, host, deadline)
            original = offer(directory, options.bin_dir, expected, kinds, options.work, deadline)
            fresh = gated_census(directory, host, deadline, expected, original)
            # Keep original jobs waiting as we add a new cohort behind the next occupied gate.
            release_calls(directory, host, deadline, fresh, 1 + options.interactive - 2, expected, released)
            wait_until(host, deadline, lambda: len(list((directory / "peer").glob("*.admitted.json"))) > len(released))
            refill = offer(directory, options.bin_dir, expected, kinds, options.work, deadline)
            replenished = gated_census(directory, host, deadline, expected, refill)
            if not (original & (set(replenished["waiting"]) | {replenished["holder"]})):
                raise RuntimeError("original cohort drained before replenishment")
            release_calls(directory, host, deadline, replenished, len(expected), expected, released)
            final = Observer(directory, host, cap, deadline)
            final.wait(lambda states, active: len(final.ready) == len(expected))
        finally:
            for job in expected:
                (directory / "peer" / f"{job}.release").touch()
    traces = verify_results(directory, expected, policy="weighted")
    windows = dict(fresh=evaluate(fresh, replenished["release_ns"], traces, expected, directory),
                   replenished=evaluate(replenished, time.monotonic_ns(), traces, expected, directory))
    overall = whole_run_bypass([fresh, replenished], traces, expected)
    checks = ("high_bound_met", "background_served_under_competition", "priority_visible")
    return dict(benchmark="physical_admissions", initial_gate_holder=1, max_consecutive_high=MAX_HIGH_BYPASSES,
                semantics="count physical solver admissions while a pre-release bound background request still waits",
                accepted=overall["high_bound_met"] and all(v[check] for v in windows.values() for check in checks),
                verified_completions=len(traces), windows=windows, whole_run=overall,
                jobs=[dict(job_id=job, job_class=expected[job][0], n=expected[job][1], **trace)
                      for job, trace in sorted(traces.items())])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin-dir", type=Path, default=ROOT / "target/release")
    parser.add_argument("--background", type=int, default=3, help="background jobs in each cohort")
    parser.add_argument("--interactive", type=int, default=16, help="interactive jobs in each cohort")
    parser.add_argument("--work", type=int, default=100_000, help="base n for both classes' totient workloads")
    parser.add_argument("--timeout", type=float, default=180)
    parser.add_argument("--observe-only", action="store_true", help="emit failing acceptance results without exit status 1")
    options = parser.parse_args()
    options.bin_dir = options.bin_dir.resolve()
    if (options.background < 1 or options.interactive < MAX_HIGH_BYPASSES + 4
            or options.work < 1 or options.work + 1 + 2 * (options.background + options.interactive) > MAX_WORK
            or not 0 < options.timeout < float("inf")):
        parser.error("require positive background/work/timeout and at least 12 interactive jobs per cohort")
    with tempfile.TemporaryDirectory(prefix="arcs-admission-") as directory:
        result = trial(Path(directory), options)
        print(json.dumps(result, sort_keys=True, allow_nan=False), flush=True)
    if not result["accepted"] and not options.observe_only:
        raise SystemExit(1)


if __name__ == "__main__":
    main()
