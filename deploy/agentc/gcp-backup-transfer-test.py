#!/usr/bin/env python3
"""Tests for how ../gcp-backup-transfer.py opens the backup repository's lock
and for the locking order of its main().

The script lives one directory up; this file lives here because the CI job
"Deploy script tests" runs every deploy/agentc/*-test.py by its name alone.
"""
import fcntl
import importlib.util
import io
import json
import os
import subprocess
import sys
import tempfile
import threading
import unittest
from pathlib import Path
from unittest import mock

HERE = Path(__file__).resolve().parent


def load(name, file):
    """Imports a script whose file name is not a valid module name."""
    spec = importlib.util.spec_from_file_location(name, file)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


transfer = load("gcp_backup_transfer", HERE.parent / "gcp-backup-transfer.py")


class RepositoryLockTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.repository = Path(directory.name)
        self.lock = self.repository / ".lock"

    def refusal(self):
        """The one-line message the transfer exits with instead of taking the lock."""
        with self.assertRaises(SystemExit) as raised:
            transfer.open_repository_lock(self.repository)
        message = raised.exception.code
        self.assertIsInstance(message, str)  # a string code prints to stderr and exits 1
        self.assertNotIn("\n", message)
        return message

    def held(self, path, mode):
        """A second holder of `path`, as the backup service would be."""
        holder = open(path, "a")
        self.addCleanup(holder.close)
        fcntl.flock(holder, mode | fcntl.LOCK_NB)
        return holder

    def test_a_missing_lock_is_named_and_nothing_is_created(self):
        message = self.refusal()
        self.assertIn(str(self.lock), message)
        self.assertIn("No backup repository lock", message)
        self.assertEqual(list(self.repository.iterdir()), [])

    def test_a_missing_repository_is_refused_the_same_way(self):
        self.repository = self.repository / "absent"
        self.assertIn("No backup repository lock", self.refusal())
        self.assertFalse(self.repository.exists())

    def test_a_symlink_is_refused_and_its_target_is_not_locked(self):
        target = self.repository / "elsewhere"
        target.touch()
        self.lock.symlink_to(target)
        self.assertIn("symbolic link", self.refusal())
        self.held(target, fcntl.LOCK_EX)  # still free: the refusal locked nothing

    def test_a_directory_or_fifo_is_refused_as_not_a_regular_file(self):
        self.lock.mkdir()
        self.assertIn("not a regular file", self.refusal())
        self.lock.rmdir()
        os.mkfifo(self.lock)
        self.assertIn("not a regular file", self.refusal())

    def test_an_existing_lock_is_opened_read_only_and_left_as_it_was(self):
        self.lock.touch(mode=0o600)
        before = self.lock.stat()
        with transfer.open_repository_lock(self.repository) as lock:
            self.assertEqual(os.get_blocking(lock.fileno()), False)
            self.assertEqual(fcntl.fcntl(lock, fcntl.F_GETFL) & os.O_ACCMODE, os.O_RDONLY)
        after = self.lock.stat()
        self.assertEqual((before.st_mode, before.st_uid, before.st_ino), (after.st_mode, after.st_uid, after.st_ino))

    def test_the_shared_lock_waits_for_an_exclusive_holder(self):
        self.lock.touch()
        self.held(self.lock, fcntl.LOCK_EX)
        with transfer.open_repository_lock(self.repository) as lock:
            with self.assertRaises(BlockingIOError):
                fcntl.flock(lock, fcntl.LOCK_SH | fcntl.LOCK_NB)

    def test_the_shared_lock_coexists_with_another_shared_holder(self):
        self.lock.touch()
        self.held(self.lock, fcntl.LOCK_SH)
        with transfer.open_repository_lock(self.repository) as lock:
            fcntl.flock(lock, fcntl.LOCK_SH | fcntl.LOCK_NB)
            with open(self.lock, "a") as writer:
                with self.assertRaises(BlockingIOError):  # and it does exclude a writer
                    fcntl.flock(writer, fcntl.LOCK_EX | fcntl.LOCK_NB)


class TransferLockTests(unittest.TestCase):
    def test_a_second_transfer_exits_one_with_one_line_and_leaves_the_first_lock(self):
        with tempfile.TemporaryDirectory() as directory:
            state = Path(directory) / "state"
            state.mkdir()
            with (state / ".lock").open("a") as first:
                fcntl.flock(first, fcntl.LOCK_EX | fcntl.LOCK_NB)  # the first transfer
                code = ("import importlib.util, sys; from pathlib import Path\n"
                        "spec = importlib.util.spec_from_file_location('t', sys.argv[1])\n"
                        "module = importlib.util.module_from_spec(spec); spec.loader.exec_module(module)\n"
                        "module.state = Path(sys.argv[2]); module.main()\n")
                second = subprocess.run([sys.executable, "-I", "-c", code, str(HERE.parent / "gcp-backup-transfer.py"),
                                         str(state)], capture_output=True, text=True)
                self.assertEqual(second.returncode, 1)
                self.assertEqual(second.stderr, "another transfer is running\n")
                self.assertNotIn("Traceback", second.stderr)
                with (state / ".lock").open("a") as probe:  # still held by the first transfer
                    with self.assertRaises(BlockingIOError):
                        fcntl.flock(probe, fcntl.LOCK_EX | fcntl.LOCK_NB)


class RecordingFcntl:
    """Stands in for the script's `fcntl`: records each flock, then does it.

    `before` runs ahead of the real call, so a test can observe the moment
    main() is about to wait on a lock.
    """

    def __init__(self, before=None):
        self.calls = []
        self.before = before

    def __getattr__(self, name):
        return getattr(fcntl, name)

    def flock(self, file, operation):
        status = os.fstat(file.fileno())
        self.calls.append(((status.st_dev, status.st_ino), operation))
        if self.before:
            self.before(self.calls[-1])
        return fcntl.flock(file, operation)


class MainTests(unittest.TestCase):
    """main() end to end, with every external command stubbed."""

    # A regression that blocks forever must fail a test, not hang it.
    BOUND = 20

    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        root = Path(directory.name)
        self.repository = root / "backups"
        self.state = root / "state"
        self.cloud = root / "cloud"
        snapshot = self.repository / "snapshots" / "2026-01-02"
        snapshot.mkdir(parents=True)
        (snapshot / "COMPLETE").touch()
        (snapshot / "data").write_text("snapshot contents")
        self.lock = self.repository / ".lock"
        self.lock.touch(mode=0o600)
        self.transfer_lock = self.state / ".lock"
        self.objects = {}  # the fake bucket
        self.commands = []  # (command name, locks held when it ran)
        self.steps = []
        self.addCleanup(os.umask, os.umask(0o022))
        for target, value in (("repository", self.repository), ("state", self.state),
                              ("run", self.fake_run), ("step", self.record_step)):
            patcher = mock.patch.object(transfer, target, value)
            patcher.start()
            self.addCleanup(patcher.stop)
        output = mock.patch.object(sys, "stdout", io.StringIO())
        output.start()
        self.addCleanup(output.stop)

    def contended(self, path):
        """Whether another open file description of `path` is refused an exclusive lock."""
        with open(path, "rb") as probe:
            try:
                fcntl.flock(probe, fcntl.LOCK_EX | fcntl.LOCK_NB)
            except BlockingIOError:
                return True
            fcntl.flock(probe, fcntl.LOCK_UN)
            return False

    def held(self):
        return self.contended(self.transfer_lock), self.contended(self.lock)

    def record_step(self, name):
        self.steps.append((name, self.held()))

    def fake_run(self, args):
        """The binary and gcloud, with the bucket kept in memory."""
        name = Path(args[0]).name
        self.commands.append((name, args[1:3], self.held()))
        if name != "gcloud":
            return json.dumps({"verified": True})
        verb = args[2]
        if verb == "cp":
            source, destination = args[3], args[4]
            if source.startswith("gs://"):
                Path(destination).write_bytes(self.objects[source])
            else:
                self.objects[destination] = Path(source).read_bytes()
            return ""
        if verb == "ls":
            return "\n".join(self.objects) + "\n"
        if verb == "rm":
            del self.objects[args[3]]
            return ""
        self.fail(f"unexpected command {args}")

    def hold_repository_lock(self, mode):
        """Another holder of the repository lock, as the backup service would be."""
        holder = open(self.lock, "a")
        self.addCleanup(holder.close)
        fcntl.flock(holder, mode | fcntl.LOCK_NB)
        return holder

    def start(self, fcntl_double):
        """Runs main() on a thread; returns (thread, outcome)."""
        outcome = {}

        def target():
            try:
                with mock.patch.object(transfer, "fcntl", fcntl_double):
                    transfer.main()
                outcome["finished"] = True
            except BaseException as error:  # reported to the test, which asserts on it
                outcome["error"] = error

        thread = threading.Thread(target=target, daemon=True)
        thread.start()
        return thread, outcome

    def finish(self, thread, outcome):
        thread.join(self.BOUND)
        self.assertFalse(thread.is_alive(), "main() did not finish in time")
        self.assertNotIn("error", outcome, outcome.get("error"))
        self.assertTrue(outcome.get("finished"))

    def test_the_locks_are_taken_in_order_and_held_for_every_step(self):
        recorder = RecordingFcntl()
        with mock.patch.object(transfer, "fcntl", recorder):
            transfer.main()
        identity = lambda path: (path.stat().st_dev, path.stat().st_ino)
        # The transfer lock without blocking, then the repository lock shared and blocking.
        self.assertEqual(recorder.calls, [
            (identity(self.transfer_lock), fcntl.LOCK_EX | fcntl.LOCK_NB),
            (identity(self.lock), fcntl.LOCK_SH),
        ])
        # Every command and step ran with both locks held.
        self.assertEqual([name for name, _ in self.steps], [
            "verify-source", "archive", "digest-archive", "upload", "download",
            "digest-download", "extract", "verify-restored", "receipt", "prune"])
        self.assertEqual([name for name, _, _ in self.commands],
                         ["agent-coordinator-server", "gcloud", "gcloud", "agent-coordinator-server", "gcloud"])
        for name, held in self.steps:
            self.assertEqual(held, (True, True), name)
        for name, arguments, held in self.commands:
            self.assertEqual(held, (True, True), f"{name} {arguments}")
        # Both are released afterwards, and the transfer reached the bucket.
        self.assertEqual(self.held(), (False, False))
        self.assertEqual(list(self.objects), [transfer.bucket + "/snapshots/2026-01-02.tar.gz"])
        receipt = json.loads((self.state / "last-verified.json").read_text())
        self.assertEqual(receipt["snapshot"], "2026-01-02")

    def test_both_locks_are_released_when_a_step_fails(self):
        def failing(args):
            raise RuntimeError("upload failed")

        with mock.patch.object(transfer, "run", failing):
            with self.assertRaises(RuntimeError):
                transfer.main()
        self.assertEqual(self.held(), (False, False))

    def test_a_nothing_to_do_run_takes_the_locks_and_releases_them(self):
        (self.state).mkdir()
        (self.state / "last-verified.json").write_text(json.dumps({"snapshot": "2026-01-02"}))
        with self.assertRaises(SystemExit) as raised:
            transfer.main()
        self.assertEqual(raised.exception.code, 0)
        self.assertEqual(self.commands, [])
        self.assertEqual(self.held(), (False, False))

    def test_main_waits_for_an_exclusive_holder_and_proceeds_once_it_is_released(self):
        holder = self.hold_repository_lock(fcntl.LOCK_EX)
        waiting = threading.Event()
        recorder = RecordingFcntl(lambda call: waiting.set() if call[1] == fcntl.LOCK_SH else None)
        thread, outcome = self.start(recorder)
        self.assertTrue(waiting.wait(self.BOUND), "main() never reached the repository lock")
        thread.join(1)  # long enough for a non-blocking or failing lock to show itself
        self.assertTrue(thread.is_alive(), f"main() did not wait: {outcome}")
        self.assertEqual((self.commands, self.steps), ([], []))
        self.assertTrue(self.contended(self.transfer_lock))  # it waits holding the transfer lock
        fcntl.flock(holder, fcntl.LOCK_UN)
        self.finish(thread, outcome)
        self.assertEqual(self.steps[0][0], "verify-source")
        self.assertEqual(self.steps[-1][0], "prune")
        self.assertEqual(self.held(), (False, False))

    def test_main_does_not_wait_for_a_shared_holder(self):
        self.hold_repository_lock(fcntl.LOCK_SH)  # held for the whole run
        thread, outcome = self.start(RecordingFcntl())
        self.finish(thread, outcome)
        self.assertEqual(self.steps[-1][0], "prune")

    def test_a_held_transfer_lock_stops_main_before_the_repository_lock_or_any_step(self):
        self.state.mkdir()
        other = open(self.transfer_lock, "a")
        self.addCleanup(other.close)
        fcntl.flock(other, fcntl.LOCK_EX | fcntl.LOCK_NB)
        recorder = RecordingFcntl()
        thread, outcome = self.start(recorder)
        thread.join(self.BOUND)
        self.assertFalse(thread.is_alive(), "main() waited for the transfer lock")
        error = outcome.get("error")
        self.assertIsInstance(error, SystemExit)  # reported, not a traceback
        self.assertEqual(error.code, "another transfer is running")
        self.assertEqual(len(recorder.calls), 1)  # the repository lock was never requested
        self.assertEqual((self.commands, self.steps), ([], []))
        self.assertFalse(self.contended(self.lock))


class ImportTests(unittest.TestCase):
    def test_importing_the_script_starts_no_transfer(self):
        """Loading the module above must not create state or take locks."""
        self.assertTrue(callable(transfer.main))
        self.assertEqual(transfer.state, Path("/var/lib/agent-coordinator-transfer"))


if __name__ == "__main__":
    unittest.main()
