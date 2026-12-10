#!/usr/bin/env python3
"""Measure a continuously refilled, capacity-limited ARCS queue using a real host and adapters.

Build with cargo build --release --locked --workspace --bins. Each JSON line is a
cold, isolated trial. Use --policy compare to alternate the order of paired policies across repeats.
"""
import argparse
from collections import Counter
from contextlib import contextmanager
import json
import math
import os
from pathlib import Path
import signal
import subprocess
import sys
import tempfile
import time

sys.dont_write_bytecode = True
from context_scaling import ROOT
from mixed_queue_checks import capacity_evidence, contention_evidence, live_read, queue_snapshot, verify_restart, verify_results
from mixed_queue_fixture import MAX_WORK, enqueue, prepare

CLASSES = ("background", "interactive")


def remaining(deadline):
    seconds = deadline - time.monotonic()
    if seconds <= 0:
        raise TimeoutError("mixed queue trial exceeded its deadline")
    return seconds


@contextmanager
def running_host(directory, binaries, *, executable=None):
    stop_file = directory / "stop"
    stop_file.unlink(missing_ok=True)
    host = binaries / "arcs-host" if executable is None else executable
    process = subprocess.Popen([host, "--config", "host.json", "--runtime", "runtime.json",
                                "--stop-file", stop_file], cwd=directory, stdin=subprocess.DEVNULL,
                               stdout=subprocess.DEVNULL, start_new_session=(os.name == "posix"))
    try:
        yield process
    finally:
        stop_file.touch()
        try:
            code = process.wait(timeout=10)
        except subprocess.TimeoutExpired:
            if os.name == "posix":
                os.killpg(process.pid, signal.SIGKILL)
            else:
                process.kill()
            process.wait()
            raise RuntimeError("ARCS host did not shut down within 10 seconds") from None
        if code:
            raise RuntimeError(f"ARCS host exited with {code}")


def wait_for_first_call(directory, host, deadline):
    # A peer's atomic receipt confirms that the real host, inputs and runtime journal are ready.
    while not any((directory / "peer").glob("*.admitted.json")):
        remaining(deadline)
        if host.poll() is not None:
            raise RuntimeError(f"host exited before the first physical call ({host.returncode})")
        time.sleep(0.01)


def offer_wave(directory, options, offered, wave, counts, deadline):
    first_id = len(offered) + 1
    # Alternate the two external producers and keep job identities and CPU inputs equal across policies.
    for index in range(max(counts)):
        for kind, count, work in zip(CLASSES, counts, (options.background_work, options.interactive_work)):
            if index >= count:
                continue
            job_id = len(offered) + 1
            n = work + job_id
            start = time.monotonic_ns()
            enqueue(directory, options.bin_dir, kind, job_id, n, timeout=remaining(deadline))
            offered[job_id] = dict(job_id=job_id, job_class=kind, wave=wave, n=n,
                                   offered_ns=start, enqueue_returned_ns=time.monotonic_ns())
    return first_id


class Observer:
    """Timestamp positive membership in the journal and the first observed completed state."""
    def __init__(self, directory, host, cap, deadline):
        self.directory, self.host, self.cap, self.deadline = directory, host, cap, deadline
        self.observations = []
        self.admission_windows = {}
        self.previous_read_started_ns = None
        self.ready = {}
        self.peak_pending = 0

    def wait(self, condition):
        while True:
            remaining(self.deadline)
            if self.host.poll() is not None:
                raise RuntimeError(f"ARCS host exited with {self.host.returncode}")
            read_started_ns = time.monotonic_ns()
            # Bracket the complete observation, including any retried snapshot.
            states = live_read(self.deadline, queue_snapshot, self.directory)
            at = time.monotonic_ns()
            unexpected = {job: state for job, state in states.items()
                          if state not in ("pending", "running", "ready_for_review")}
            if unexpected:
                raise RuntimeError(f"unexpected job states: {unexpected}")
            active = sum(state != "ready_for_review" for state in states.values())
            if active > self.cap:
                raise RuntimeError(f"observed {active} active jobs, capacity is {self.cap}")
            self.peak_pending = max(self.peak_pending, active)
            for job, state in states.items():
                if job not in self.admission_windows:
                    # The prior snapshot did not contain this job. SQLite can establish its
                    # snapshot at any point in a read, so its start is the safe lower bound.
                    self.admission_windows[job] = (self.previous_read_started_ns, at)
                if state == "ready_for_review":
                    self.ready.setdefault(job, at)
            self.previous_read_started_ns = read_started_ns
            waiting = {job: state for job, state in states.items() if state != "ready_for_review"}
            if not self.observations or self.observations[-1][1] != waiting:
                self.observations.append((at, waiting))
            if condition(states, active):
                return
            time.sleep(0.01)


def distribution(values):
    ordered = sorted(values)

    def percentile(p):
        return round(ordered[math.ceil(p * len(ordered)) - 1] / 1e6, 3)

    return dict(count=len(ordered), p50=percentile(.5), p95=percentile(.95), max=percentile(1))


def summarize(records, witnesses, long_wait_ms):
    waiting = [r["admitted_ns"] - r["offered_ns"] for r in records]
    long_waits = [r["job_id"] for r, wait in zip(records, waiting) if wait >= long_wait_ms * 1e6]
    jobs = {r["job_id"] for r in records}
    return dict(
        jobs=len(records), offer_to_peer_admission_ms=distribution(waiting),
        offer_to_journal_ms={
            "lower": distribution([r["journal_earliest_ns"] - r["offered_ns"] for r in records]),
            "upper": distribution([r["journal_latest_ns"] - r["offered_ns"] for r in records]),
        },
        journal_to_peer_ms={
            "lower": distribution([r["admitted_ns"] - r["journal_latest_ns"] for r in records]),
            "upper": distribution([r["admitted_ns"] - r["journal_earliest_ns"] for r in records]),
        },
        offer_to_observed_review_ms=distribution([r["review_observed_ns"] - r["offered_ns"] for r in records]),
        solver_cpu_ms=distribution([r["cpu_ns"] for r in records]),
        long_wait_count=len(long_waits), long_wait_job_ids=long_waits,
        completed_under_admitted_competition=sum(w["completed"] in jobs for w in witnesses),
    )


def expected_jobs(offered):
    return {job: (record["job_class"], record["n"]) for job, record in offered.items()}


def trial(directory, options, repeat, policy):
    cap = options.pending_slots
    prepare(directory, options.bin_dir, cap, policy=policy)
    deadline = time.monotonic() + options.timeout
    offered, refills = {}, []
    gate = directory / "dispatch.gate"
    # Initial offers are queued before host startup. Their timings are kept out of the refilled workload.
    offer_wave(directory, options, offered, 0, (cap + 2, cap + 2), deadline)
    with running_host(directory, options.bin_dir) as host:
        observer = Observer(directory, host, cap, deadline)
        try:
            wait_for_first_call(directory, host, deadline)
            observer.wait(lambda states, active: active == cap)
            saturation = live_read(deadline, capacity_evidence, directory, expected_jobs(offered), cap)
            gate_open_ns = time.monotonic_ns()
            gate.touch()
            for wave in range(1, options.waves + 1):
                previously_offered = len(offered)
                observer.wait(lambda states, active: len(observer.ready) >= previously_offered - cap)
                outstanding = previously_offered - len(observer.ready)
                if outstanding <= 0:
                    raise RuntimeError(f"queue drained before refill {wave}")
                first = offer_wave(directory, options, offered, wave,
                                   (options.background_per_wave, options.interactive_per_wave), deadline)
                refills.append(dict(wave=wave, first_job_id=first, previously_offered=previously_offered,
                                    outstanding_at_trigger=outstanding))
            observer.wait(lambda states, active: len(observer.ready) == len(offered))
        finally:
            gate.touch()  # Allow a gated worker to exit cleanly if a validation fails.
    expected = expected_jobs(offered)
    traces = verify_results(directory, expected, policy=policy)
    contention = contention_evidence(observer.observations, traces, expected)
    records = []
    for job, submission in offered.items():
        record = dict(submission, **traces[job], review_observed_ns=observer.ready[job])
        previous_read, first_seen = observer.admission_windows[job]
        earliest = max(record["offered_ns"], previous_read or record["offered_ns"])
        latest = min(first_seen, record["admitted_ns"])
        record.update(journal_earliest_ns=earliest, journal_latest_ns=latest)
        if not (record["offered_ns"] <= earliest <= latest <= record["admitted_ns"] <= record["start_ns"]
                <= record["stop_ns"] <= record["review_observed_ns"]):
            raise RuntimeError(f"inconsistent peer and journal clocks for job {job}")
        records.append(record)
    for refill in refills:
        first = refill["first_job_id"]
        at = offered[first]["offered_ns"]
        previous = Counter(offered[job]["job_class"] for job in range(1, first) if traces[job]["stop_ns"] > at)
        if not previous:
            raise RuntimeError(f"no prior computation remained at the start of refill {refill['wave']}")
        refill["previous_jobs_unfinished_at_offer"] = dict(previous)
    # Reopen the same two input journals, task journal and Core. Two fresh jobs must finish
    # without replaying physical solver calls or changing any measured job's result.
    measured_count = len(offered)
    restart_ns = time.monotonic_ns()
    with running_host(directory, options.bin_dir) as host:
        offer_wave(directory, options, offered, options.waves + 1, (1, 1), deadline)
        reopened = Observer(directory, host, cap, deadline)
        reopened.wait(lambda states, active: len(reopened.ready) == len(offered))
    after = verify_results(directory, expected_jobs(offered), policy=policy)
    verify_restart(traces, after, restart_ns)
    phases = {}
    for phase, initial in (("initial_gated_fill", True), ("post_gate_refills", False)):
        phases[phase] = {}
        for kind in CLASSES:
            jobs = [r for r in records if r["job_class"] == kind and (r["wave"] == 0) == initial]
            phases[phase][kind] = summarize(jobs, contention[kind], options.long_wait_ms)
    return dict(
        benchmark="mixed_queue", policy=policy, repeat=repeat, max_pending_jobs=cap,
        max_jobs_per_tick=1, max_concurrent_reasoning=1, long_wait_threshold_ms=options.long_wait_ms,
        background_per_refill=options.background_per_wave, interactive_per_refill=options.interactive_per_wave,
        measured_jobs=measured_count, initial_gate_open_ns=gate_open_ns, saturation=saturation,
        peak_observed_pending_jobs=observer.peak_pending, refills=refills,
        timing=dict(clock="monotonic_ns", offer="immediately before production enqueue CLI",
                    journal="commit bracketed by the prior negative read and first positive read, bounded by offer and peer receipt",
                    peer_admission="peer receipt of reason_v2, before initial gate",
                    review="first observed ready_for_review in read-only journal census",
                    percentile="nearest rank over jobs within the named class and phase",
                    refill="offer next burst when prior offered minus observed review completions reaches pending limit",
                    long_wait="offer to peer admission, at least long_wait_threshold_ms"),
        by_phase=phases,
        completed_under_admitted_competition={kind: len(contention[kind]) for kind in CLASSES},
        contention_witnesses=contention, jobs=records,
        restart=dict(start_ns=restart_ns, prior_jobs_revalidated=measured_count,
                     fresh_job_ids=sorted(set(after) - set(traces)), verified_total=len(after)),
    )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin-dir", type=Path, default=ROOT / "target/release")
    parser.add_argument("--policy", choices=("weighted", "equal", "compare"), default="weighted",
                        help="compare runs both policies with identical inputs and alternates their order")
    parser.add_argument("--repeats", type=int, default=1)
    parser.add_argument("--pending-slots", type=int, default=4)
    parser.add_argument("--waves", type=int, default=3, help="post-gate replenishments, each offering both classes")
    parser.add_argument("--background-per-wave", type=int, default=4)
    parser.add_argument("--interactive-per-wave", type=int, default=2)
    parser.add_argument("--background-work", type=int, default=250_000, help="base n for background totient computations")
    parser.add_argument("--interactive-work", type=int, default=35_000, help="base n for interactive computations")
    parser.add_argument("--long-wait-ms", type=float, default=500,
                        help="report post-offer waits to physical peer admission at or above this threshold")
    parser.add_argument("--timeout", type=float, default=180, help="whole trial deadline in seconds")
    options = parser.parse_args()
    options.bin_dir = options.bin_dir.resolve()
    if (options.waves < 2 or options.repeats < 1 or not 2 <= options.pending_slots <= 100_000
            or min(options.background_per_wave, options.interactive_per_wave) < 1
            or not math.isfinite(options.timeout) or options.timeout <= 0
            or not math.isfinite(options.long_wait_ms) or options.long_wait_ms < 0):
        parser.error("require at least two post-gate waves, at least one job of each class per wave and valid limits")
    job_count = 2 * (options.pending_slots + 2) + options.waves * (options.background_per_wave + options.interactive_per_wave) + 2
    if min(options.background_work, options.interactive_work) < 1 or max(options.background_work, options.interactive_work) + job_count > MAX_WORK:
        parser.error(f"work plus job ID must be in 1..{MAX_WORK}")
    for name in ("arcs-host", "arcs-json-input"):
        if not (options.bin_dir / name).is_file():
            parser.error(f"missing {options.bin_dir / name}; build the release host and input adapter first")
    for repeat in range(1, options.repeats + 1):
        policies = (options.policy,)
        if options.policy == "compare":
            policies = ("weighted", "equal") if repeat % 2 else ("equal", "weighted")
        for policy in policies:
            with tempfile.TemporaryDirectory(prefix="arcs-mixed-queue-") as directory:
                result = trial(Path(directory), options, repeat, policy)
                print(json.dumps(result, allow_nan=False, sort_keys=True), flush=True)


if __name__ == "__main__":
    main()
