"""Regression tests for live SQLite observations and the physical admission acceptance check."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
import json
from pathlib import Path
import sqlite3
import tempfile
import threading
import time
import unittest

from mixed_queue_checks import live_read, queue_snapshot, verify_results
from physical_admissions import read_class_clock, whole_run_bypass


class LiveReadTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.directory = Path(temporary.name)
        self.runtime = self.directory / "runtime.sqlite"
        self.core = self.directory / "core.sqlite"
        with closing(sqlite3.connect(self.runtime)) as db:
            db.executescript("""
                CREATE TABLE runtime_jobs(input_version, state);
                INSERT INTO runtime_jobs VALUES('v1', 'pending');
                CREATE TABLE runtime_dispatch_classes(priority, selections, cursor);
                INSERT INTO runtime_dispatch_classes VALUES(0, 4, 1), (3, 10, 2);
            """)
        with closing(sqlite3.connect(self.core)) as db:
            db.executescript("""
                CREATE TABLE artifact_versions(version_id, artifact_json);
                INSERT INTO artifact_versions VALUES('v1', '{"payload":{"job_id":7}}');
            """)

    def check_recovery(self, blocker, probe, code, expected):
        blocked = threading.Event()
        errors = []

        def observe():
            try:
                return probe()
            except sqlite3.OperationalError as error:
                errors.append(error.sqlite_errorcode)
                blocked.set()
                raise

        with ThreadPoolExecutor(max_workers=1) as workers:
            result = workers.submit(live_read, time.monotonic() + 5, observe)
            try:
                self.assertTrue(blocked.wait(3), "expected an actual SQLite lock conflict")
            finally:
                blocker.commit()
            self.assertEqual(result.result(timeout=5), expected)
        self.assertEqual(set(errors), {code})

    def test_locked_attached_core_recovers_and_reads_the_committed_job(self):
        with closing(sqlite3.connect(self.core)) as blocker:
            blocker.execute("BEGIN EXCLUSIVE")
            blocker.execute("""UPDATE artifact_versions SET artifact_json='{"payload":{"job_id":8}}'""")
            self.check_recovery(blocker, lambda: queue_snapshot(self.directory),
                                sqlite3.SQLITE_BUSY, {8: "pending"})

    def test_extended_table_lock_recovers_for_the_scheduler_clock(self):
        shared = self.runtime.as_uri() + "?cache=shared"
        with closing(sqlite3.connect(shared, uri=True)) as blocker:
            blocker.execute("UPDATE runtime_dispatch_classes SET selections=6 WHERE priority=0")
            with closing(sqlite3.connect(shared + "&mode=ro", uri=True, timeout=0, check_same_thread=False)) as reader:
                self.check_recovery(blocker, lambda: read_class_clock(reader),
                                    sqlite3.SQLITE_LOCKED_SHAREDCACHE, (6, 1, 10))

    def test_lock_outliving_deadline_preserves_sqlite_cause(self):
        with closing(sqlite3.connect(self.core)) as blocker:
            blocker.execute("BEGIN EXCLUSIVE")
            deadline = time.monotonic() + .1
            with self.assertRaises(TimeoutError) as caught:
                live_read(deadline, queue_snapshot, self.directory)
            self.assertEqual(caught.exception.__cause__.sqlite_errorcode, sqlite3.SQLITE_BUSY)
            self.assertGreaterEqual(time.monotonic(), deadline)
            # A default five-second SQLite busy handler must not swallow a short deadline.
            self.assertLess(time.monotonic(), deadline + 2)

    def test_sql_and_validation_errors_are_not_retried(self):
        calls = 0

        def observe():
            nonlocal calls
            calls += 1
            return queue_snapshot(self.directory)

        with closing(sqlite3.connect(self.runtime)) as db:
            db.executescript("INSERT INTO runtime_jobs SELECT * FROM runtime_jobs")
            with self.assertRaisesRegex(RuntimeError, "duplicate job ID"):
                live_read(time.monotonic() + 2, observe)
            self.assertEqual(calls, 1)
            db.execute("DROP TABLE runtime_jobs")
            with self.assertRaises(sqlite3.OperationalError) as caught:
                live_read(time.monotonic() + 2, observe)
            self.assertEqual(caught.exception.sqlite_errorcode, sqlite3.SQLITE_ERROR)
            self.assertEqual(calls, 2)


class SolverIdentityTests(unittest.TestCase):
    def test_distinct_jobs_cannot_share_a_request_or_invocation_id(self):
        expected = {1: ("background", 10), 2: ("interactive", 11)}
        with tempfile.TemporaryDirectory() as directory:
            peer = Path(directory) / "peer"
            peer.mkdir()
            for field in ("request_id", "invocation_id"):
                with self.subTest(field=field):
                    first = dict(job_id=1, request_id="r1", invocation_id="i1")
                    second = dict(job_id=2, request_id="r2", invocation_id="i2")
                    second[field] = first[field]
                    (peer / "attempts.jsonl").write_text("\n".join(map(json.dumps, (first, second))) + "\n")
                    with self.assertRaisesRegex(RuntimeError, f"duplicate {field}"):
                        verify_results(directory, expected)


class PhysicalBoundTests(unittest.TestCase):
    def test_refill_cannot_reset_eight_plus_eight_high_admissions(self):
        binding = {"request_id": "waiting", "sequence": 17, "input_version_id": "input"}
        for background_start, first_bound, expected_high in (
                (False, True, list(range(1, 17))),
                (True, True, list(range(1, 9))),
                (False, False, list(range(9, 17)))):
            with self.subTest(background_start=background_start, first_bound=first_bound):
                order = list(range(1, 9)) + ([18] if background_start else []) + list(range(9, 18))
                traces = {job: {"admitted_ns": 10 * i} for i, job in enumerate(order, 1)}
                expected = {job: ("interactive" if job < 17 else "background", 10) for job in order}
                censuses = [{"observed_ns": 0, "bound_waiters": {17: binding} if first_bound else {}},
                            {"observed_ns": traces[9]["admitted_ns"] - 1, "bound_waiters": {17: binding}}]
                result = whole_run_bypass(censuses, traces, expected)
                self.assertEqual(result["high_jobs"], expected_high)
                self.assertEqual(result["already_waiting_background"]["job_id"], 17)
                self.assertEqual(result["high_bound_met"], len(expected_high) <= 8)


if __name__ == "__main__":
    unittest.main()
