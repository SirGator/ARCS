"""Two classes of durable tasks waiting on distinct subjects of a third JSON input."""
import json
from pathlib import Path
import subprocess
import time

from context_scaling import CONFIG, read, write
from mixed_queue_fixture import enqueue, prepare

SIGNAL_ADAPTER = "mixed.input.signal"
SIGNAL_SCHEMA = "arcs.signal.event_resume.v1"
CAPABILITY = "task.submit"
CATEGORIES = ("background", "interactive", "unmatched")


def signal_label(category):
    if category not in CATEGORIES:
        raise ValueError(f"unknown wake signal category: {category}")
    return f"wake-{category}"


def signal_subject(category):
    """Core input subjects contain the byte-length-prefixed adapter, capability and external subject."""
    parts = (SIGNAL_ADAPTER, CAPABILITY, signal_label(category))
    return "input:" + ":".join(f"{len(part.encode('utf-8'))}:{part}" for part in parts)


def prepare_waiters(directory, binaries, count, *, deadline=None):
    """Preload each task once. The only reasoning lane is open as soon as its activation matches."""
    if type(count) is not int or count < 2 or count % 2:
        raise ValueError("count must be a positive even number of at least two")
    directory = Path(directory).resolve()
    binaries = Path(binaries).resolve()
    prepare(directory, binaries, count)
    host = read(directory / "host.json")
    host["schemas"].append("signal-schema.json")
    write(directory / "signal-schema.json", {
        "$id": SIGNAL_SCHEMA, "type": "object", "required": ["category"],
        "additionalProperties": False, "properties": {"category": {"type": "string"}},
    })
    write(directory / "signal-input.json", dict(adapter_id=SIGNAL_ADAPTER, capability_id=CAPABILITY,
                                                schema_id=SIGNAL_SCHEMA, events=[]))
    write(directory / "signal-grant.json", dict(read(CONFIG / "wake-grant.json"), adapter_id=SIGNAL_ADAPTER))
    host["adapters"].append(dict(program=str(binaries / "arcs-json-input"), profile="signal-input.json",
                                 args=[{"path": "signal-input.sqlite"}], grant_file="signal-grant.json"))
    write(directory / "host.json", host)
    runtime = read(directory / "runtime.json")
    for route in runtime["routes"]:
        route["activation"] = dict(kind="on_event", source=dict(adapter_id=SIGNAL_ADAPTER, capability_id=CAPABILITY),
                                   schema_id=SIGNAL_SCHEMA, subject=signal_subject(route["id"]))
    write(directory / "runtime.json", runtime)
    (directory / "dispatch.gate").touch()
    expected = {}
    for job_id in range(1, count + 1):
        kind = "background" if job_id % 2 else "interactive"
        n = 30_000 + job_id
        timeout = 10 if deadline is None else deadline - time.monotonic()
        if timeout <= 0:
            raise TimeoutError("deadline expired while seeding event waiters")
        enqueue(directory, binaries, kind, job_id, n, timeout=timeout)
        expected[job_id] = (kind, n)
    return expected


def send_signal(directory, binaries, category, *, timeout):
    """Offer one identified signal via the production JSON adapter."""
    directory = Path(directory).resolve()
    label = signal_label(category)
    path = Path("offers") / f"{label}.json"
    with (directory / path).open("x", encoding="utf-8") as output:
        json.dump(dict(id=label, subject=label, reference=label, payload={"category": category}), output)
    subprocess.run([Path(binaries).resolve() / "arcs-json-input", "--enqueue", "signal-input.json",
                    "signal-input.sqlite", path], cwd=directory, check=True, stdout=subprocess.DEVNULL,
                   timeout=timeout)
