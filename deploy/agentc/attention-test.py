#!/usr/bin/env python3
"""Tests for attention.py against local fake coordinator and ntfy servers."""
import base64
import contextlib
import importlib.util
import io
import json
import os
import re
import socket
import socketserver
import ssl
import subprocess
import tempfile
import threading
import time
import unittest
from datetime import datetime, timezone
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from unittest import mock

HERE = Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location("attention", HERE / "attention.py")
attention = importlib.util.module_from_spec(spec)
spec.loader.exec_module(attention)

TOKEN = "t" * 40
ACK_URL = "https://agents.example/api/v1/projects/p/digest/ack?token=123.abc"
DAY = 86400.0
START = 1_790_000_000.0
DIGEST = {"project_id": "p", "window_hours": 24, "since": "a", "until": "2026-10-08T00:00:00.000Z",
          "proceeded_decisions": [{"decision_id": "d1", "question": "Rename the flag?",
                                   "proceeded_with": "Rename", "proceeded_at": "x",
                                   "affected_task_ids": ["t1"],
                                   "affected_tasks": [{"task_id": "t1", "title": "Rename work"}]}],
          "pending_reversible_decisions": [],
          "hri": {"count": 2, "stalled_tasks": 1,
                  "items": [{"code": "stalled_task", "task_id": "t2", "title": "Stubborn task"},
                            {"code": "integrator_report", "gate": "flaky", "task_title": "Flaky work",
                             "report": {"task_id": "t3", "details": {"log": "RAW-LOG"}}}]}}


class Fake:
    """A coordinator and an ntfy topic on loopback ports."""

    def __init__(self):
        self.next_status = 200
        self.last_read_at = None
        self.withhold_ack_link = False
        self.digest_queries = []
        self.digest_stalls = []  # seconds each next digest request waits before answering
        self.pages = []
        self.coordinator_tokens = []
        self.reports = []
        self.tasks = []
        self.workflows = {}
        fake = self

        class Coordinator(BaseHTTPRequestHandler):
            def do_GET(self):
                fake.coordinator_tokens.append(self.headers.get("Authorization"))
                status, body = 200, {"data": {"status": "ok"}}
                if self.path.startswith("/api/v1/projects/p/next"):
                    status, body = fake.next_status, {"data": {"action": None}}
                elif self.path.startswith("/api/v1/projects/p/integrator/reports"):
                    body = {"data": {"project_id": "p", "items": fake.reports, "next_before": None}}
                elif self.path.startswith("/api/v1/projects/p/tasks/") and self.path.endswith("/workflow"):
                    task = self.path.split("/")[-2]
                    body = {"data": {"integration_blocked": fake.workflows.get(task)}}
                elif self.path.startswith("/api/v1/projects/p/tasks"):
                    body = {"data": {"items": fake.tasks, "next_cursor": None}}
                elif self.path.startswith("/api/v1/projects/p/digest"):
                    fake.digest_queries.append(self.path)
                    if fake.digest_stalls:
                        time.sleep(fake.digest_stalls.pop(0))
                    body = {"data": {**DIGEST, "last_read_at": fake.last_read_at,
                                     "ack_link": {"url": ACK_URL, "expires_at": "later"}
                                     if "ack_link=true" in self.path and not fake.withhold_ack_link
                                     else None}}
                self.send_response(status)
                self.end_headers()
                self.wfile.write(json.dumps(body).encode())

            def log_message(self, *args):
                pass

        class Ntfy(BaseHTTPRequestHandler):
            def do_POST(self):
                size = int(self.headers.get("Content-Length", 0))
                fake.pages.append((self.path, self.rfile.read(size).decode(),
                                   self.headers.get("Title")))
                self.send_response(200)
                self.end_headers()

            def log_message(self, *args):
                pass

        self.servers = [ThreadingHTTPServer(("127.0.0.1", 0), h) for h in (Coordinator, Ntfy)]
        for server in self.servers:
            threading.Thread(target=server.serve_forever, daemon=True).start()
        self.url = f"http://127.0.0.1:{self.servers[0].server_port}"
        self.ntfy = f"http://127.0.0.1:{self.servers[1].server_port}"

    def close(self):
        for server in self.servers:
            server.shutdown()
            server.server_close()


PASSWORD = "app-password-s3cret"
SMTP_USER = "digest@example.org"


class FakeSmtp:
    """A loopback SMTP server that offers STARTTLS (or implicit TLS) and AUTH PLAIN/LOGIN."""

    def __init__(self, certdir, implicit_tls=False, accept_password=PASSWORD):
        self.messages = []
        self.logins = []
        self.plain_commands = []
        self.accept_password = accept_password
        fake = self
        self.context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        self.context.load_cert_chain(certdir / "cert.pem", certdir / "key.pem")

        class Handler(socketserver.StreamRequestHandler):
            def reply(self, text):
                self.wfile.write(text.encode() + b"\r\n")
                self.wfile.flush()

            def line(self):
                return self.rfile.readline().decode().rstrip("\r\n")

            def handle(self):
                tls = implicit_tls
                if tls:
                    self.upgrade()
                self.reply("220 fake ESMTP")
                while True:
                    line = self.line()
                    verb = line.split(" ")[0].upper()
                    if not line:
                        return
                    if verb == "EHLO":
                        self.wfile.write(b"250-fake\r\n")
                        if not tls:
                            self.wfile.write(b"250-STARTTLS\r\n")
                        else:
                            self.wfile.write(b"250-AUTH PLAIN LOGIN\r\n")
                        self.reply("250 8BITMIME")
                    elif verb == "STARTTLS":
                        self.reply("220 go ahead")
                        self.upgrade()
                        tls = True
                    elif verb == "AUTH":
                        if not tls:
                            fake.plain_commands.append(line.split(" ")[0])
                        self.auth(line)
                    elif verb == "MAIL" or verb == "RCPT":
                        self.reply("250 ok")
                    elif verb == "DATA":
                        self.reply("354 go")
                        data = []
                        while (row := self.line()) != ".":
                            data.append(row)
                        fake.messages.append("\n".join(data))
                        self.reply("250 queued")
                    elif verb == "QUIT":
                        self.reply("221 bye")
                        return
                    else:
                        self.reply("250 ok")

            def upgrade(self):
                self.connection = fake.context.wrap_socket(self.connection, server_side=True)
                self.rfile = self.connection.makefile("rb")
                self.wfile = self.connection.makefile("wb")

            def auth(self, line):
                parts = line.split(" ")
                if parts[1].upper() == "PLAIN":
                    blob = parts[2] if len(parts) > 2 else (self.reply("334 ") or self.line())
                    _, user, password = base64.b64decode(blob).decode().split("\0")
                else:
                    self.reply("334 " + base64.b64encode(b"Username:").decode())
                    user = base64.b64decode(self.line()).decode()
                    self.reply("334 " + base64.b64encode(b"Password:").decode())
                    password = base64.b64decode(self.line()).decode()
                fake.logins.append(user)
                if password == fake.accept_password:
                    self.reply("235 2.7.0 accepted")
                else:
                    self.reply(f"535 5.7.8 rejected {password} for {user}")

        class Server(socketserver.ThreadingTCPServer):
            daemon_threads = True
            allow_reuse_address = True

        self.server = Server(("127.0.0.1", 0), Handler)
        self.port = self.server.server_address[1]
        threading.Thread(target=self.server.serve_forever, args=(0.05,), daemon=True).start()

    def close(self):
        self.server.shutdown()
        self.server.server_close()


def make_certificate(directory):
    """A self-signed certificate for 127.0.0.1 and localhost; returns its client context."""
    subprocess.run(["openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "2",
                    "-subj", "/CN=localhost", "-addext", "subjectAltName=DNS:localhost,IP:127.0.0.1",
                    "-keyout", str(directory / "key.pem"), "-out", str(directory / "cert.pem")],
                   check=True, capture_output=True)
    context = ssl.create_default_context(cafile=str(directory / "cert.pem"))
    return context


class SmtpRelayTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.certs = tempfile.TemporaryDirectory()
        cls.addClassCleanup(cls.certs.cleanup)
        cls.certdir = Path(cls.certs.name)
        cls.context = make_certificate(cls.certdir)

    def setUp(self):
        self.fake = Fake()
        self.addCleanup(self.fake.close)
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.dir = Path(self.tmp.name)
        self.token = self.dir / "token"
        self.token.write_text(TOKEN + "\n")
        self.token.chmod(0o400)
        self.password_file = self.dir / "smtp-password"
        self.password_file.write_text(PASSWORD + "\n")
        self.password_file.chmod(0o400)
        patch = mock.patch.object(attention, "tls_context", lambda: self.context)
        patch.start()
        self.addCleanup(patch.stop)

    def digest(self, smtp, *extra, environ=None):
        argv = ["digest", "--url", self.fake.url, "--project", "p", "--token-file", str(self.token),
                "--mail-to", "me@example.org", "--smtp-host", "localhost",
                "--smtp-port", str(smtp.port), *extra]
        out, err = io.StringIO(), io.StringIO()
        with mock.patch.dict(os.environ, environ or {}), \
                contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            try:
                code = attention.main(argv)
            except SystemExit as exit_:
                code = exit_.code
        return code, out.getvalue() + (code if isinstance(code, str) else "") + err.getvalue()

    def serve(self, **kwargs):
        smtp = FakeSmtp(self.certdir, **kwargs)
        self.addCleanup(smtp.close)
        return smtp

    def test_starttls_then_login_delivers_the_digest(self):
        smtp = self.serve()
        code, output = self.digest(smtp, "--smtp-tls", "starttls", "--smtp-user", SMTP_USER,
                                   "--smtp-password-file", str(self.password_file))
        self.assertEqual(code, 0, output)
        self.assertEqual(smtp.logins, [SMTP_USER])
        self.assertEqual(smtp.plain_commands, [], "the login happened only after STARTTLS")
        self.assertEqual(len(smtp.messages), 1)
        self.assertIn("Rename the flag?", smtp.messages[0])
        self.assertNotIn(PASSWORD, output)

    def test_implicit_tls_logs_in_and_delivers(self):
        smtp = self.serve(implicit_tls=True)
        code, output = self.digest(smtp, "--smtp-tls", "tls", "--smtp-user", SMTP_USER,
                                   "--smtp-password-file", str(self.password_file))
        self.assertEqual(code, 0, output)
        self.assertEqual((smtp.logins, len(smtp.messages)), ([SMTP_USER], 1))

    def test_starttls_is_the_default_when_a_password_file_is_set_and_comes_from_the_environment(self):
        smtp = self.serve()
        env = {"ATTENTION_SMTP_USER": SMTP_USER, "ATTENTION_SMTP_PASSWORD_FILE": str(self.password_file)}
        code, output = self.digest(smtp, environ=env)
        self.assertEqual(code, 0, output)
        self.assertEqual(smtp.logins, [SMTP_USER])

    def test_a_refused_login_exits_non_zero_without_the_secret_in_the_output(self):
        smtp = self.serve(accept_password="another-password")
        code, output = self.digest(smtp, "--smtp-user", SMTP_USER,
                                   "--smtp-password-file", str(self.password_file))
        self.assertNotIn(code, (0, None))
        self.assertIn("SMTPAuthenticationError 535", output)
        self.assertEqual(smtp.messages, [])
        self.assertNotIn(PASSWORD, output)
        self.assertNotIn(TOKEN, output)

    def test_the_unauthenticated_path_still_works_in_the_clear(self):
        sent = []

        class Plain(socketserver.StreamRequestHandler):
            def handle(self):
                self.wfile.write(b"220 plain\r\n")
                while line := self.rfile.readline().decode().rstrip("\r\n"):
                    verb = line.split(" ")[0].upper()
                    if verb == "DATA":
                        self.wfile.write(b"354 go\r\n")
                        body = []
                        while (row := self.rfile.readline().decode().rstrip("\r\n")) != ".":
                            body.append(row)
                        sent.append("\n".join(body))
                        self.wfile.write(b"250 queued\r\n")
                    elif verb == "QUIT":
                        self.wfile.write(b"221 bye\r\n")
                        return
                    else:
                        self.wfile.write(b"250 ok\r\n")

        server = socketserver.ThreadingTCPServer(("127.0.0.1", 0), Plain)
        server.daemon_threads = True
        threading.Thread(target=server.serve_forever, args=(0.05,), daemon=True).start()
        self.addCleanup(lambda: (server.shutdown(), server.server_close()))
        smtp = mock.Mock(port=server.server_address[1])
        self.assertEqual(self.digest(smtp)[0], 0)
        self.assertEqual(len(sent), 1)
        self.assertIn("Rename the flag?", sent[0])

    def test_login_settings_must_be_complete_private_and_encrypted(self):
        smtp = self.serve()
        self.password_file.chmod(0o440)
        code, output = self.digest(smtp, "--smtp-user", SMTP_USER,
                                   "--smtp-password-file", str(self.password_file))
        self.assertIn("readable by other users", output)
        self.assertNotIn(PASSWORD, output)
        self.password_file.chmod(0o400)
        self.assertIn("needs --smtp-password-file", self.digest(smtp, "--smtp-user", SMTP_USER)[1])
        self.assertIn("needs --smtp-user",
                      self.digest(smtp, "--smtp-password-file", str(self.password_file))[1])
        self.assertIn("without TLS", self.digest(smtp, "--smtp-tls", "none", "--smtp-user", SMTP_USER,
                                                 "--smtp-password-file", str(self.password_file))[1])
        self.assertEqual((smtp.logins, smtp.messages), ([], []))

    def test_tls_mode_and_port_defaults(self):
        with mock.patch.dict(os.environ, clear=True):
            args = attention.parse(["digest"])
            self.assertEqual((args.smtp_tls, args.smtp_port, args.smtp_user, args.smtp_password_file),
                             (None, None, None, None))
        with mock.patch.dict(os.environ, {"ATTENTION_SMTP_TLS": "tls", "ATTENTION_SMTP_USER": "u",
                                          "ATTENTION_SMTP_PASSWORD_FILE": "/f"}):
            args = attention.parse(["digest"])
            self.assertEqual((args.smtp_tls, args.smtp_user, args.smtp_password_file), ("tls", "u", "/f"))
        with mock.patch.dict(os.environ, {"ATTENTION_SMTP_TLS": "ssl"}):
            with contextlib.redirect_stderr(io.StringIO()), self.assertRaises(SystemExit):
                attention.parse(["digest"])
        self.assertEqual(attention.SMTP_PORTS, {"starttls": 587, "tls": 465, "none": 25})

    def test_the_relay_port_follows_the_tls_mode(self):
        calls = []

        class Smtp:
            def __init__(self, host, port, timeout, context=None):
                calls.append((type(self).__name__, port))
                raise OSError("stop")

        class SmtpSsl(Smtp):
            pass

        with mock.patch.object(attention.smtplib, "SMTP", Smtp), \
                mock.patch.object(attention.smtplib, "SMTP_SSL", SmtpSsl):
            for extra in ([], ["--smtp-tls", "tls"], ["--smtp-tls", "none"],
                          ["--smtp-user", "u", "--smtp-password-file", str(self.password_file)]):
                argv = ["digest", "--url", self.fake.url, "--project", "p", "--token-file",
                        str(self.token), "--mail-to", "me@example.org", "--smtp-host", "h", *extra]
                with mock.patch.dict(os.environ), contextlib.redirect_stdout(io.StringIO()), \
                        self.assertRaises(SystemExit):
                    for name in [name for name in os.environ if name.startswith("ATTENTION_")]:
                        del os.environ[name]
                    attention.main(argv)
        self.assertEqual(calls, [("Smtp", 25), ("SmtpSsl", 465), ("Smtp", 25), ("Smtp", 587)])


class AttentionTests(unittest.TestCase):
    def setUp(self):
        self.fake = Fake()
        self.addCleanup(self.fake.close)
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.dir = Path(self.tmp.name)
        self.token = self.dir / "token"
        self.token.write_text(TOKEN + "\n")
        self.token.chmod(0o400)
        self.heartbeat = self.dir / "heartbeat.json"
        self.beat()

    def beat(self, age_seconds=1):
        self.heartbeat.write_text(json.dumps({"at_ms": int((time.time() - age_seconds) * 1000)}))

    def canary(self, *extra):
        argv = ["canary", "--url", self.fake.url, "--project", "p", "--token-file", str(self.token),
                "--heartbeat", str(self.heartbeat), "--ntfy-topic", "alerts",
                "--ntfy-url", self.fake.ntfy, *extra]
        err = io.StringIO()
        with contextlib.redirect_stderr(err):
            code = attention.main(argv)
        return code, err.getvalue()

    def test_a_group_or_other_readable_token_is_refused(self):
        for mode in (0o440, 0o404, 0o644):
            self.token.chmod(mode)
            with self.assertRaises(SystemExit) as refused:
                self.canary()
            self.assertIn("readable by other users", str(refused.exception))
            self.assertNotIn(TOKEN, str(refused.exception))
        self.assertEqual(self.fake.pages, [])
        self.token.chmod(0o400)
        self.assertEqual(self.canary()[0], 0)

    def test_a_group_readable_token_stops_the_digest_too(self):
        self.token.chmod(0o440)
        with self.assertRaises(SystemExit) as refused:
            attention.main(["digest", "--url", self.fake.url, "--project", "p", "--token-file", str(self.token)])
        self.assertIn("readable by other users", str(refused.exception))

    def test_a_healthy_loop_pages_nobody(self):
        self.assertEqual(self.canary()[0], 0)
        self.assertEqual(self.fake.pages, [])

    def test_a_canary_failure_produces_one_ntfy_page(self):
        self.fake.next_status = 500
        code, err = self.canary()
        self.assertEqual(code, 1)
        self.assertEqual(len(self.fake.pages), 1)
        path, body, _ = self.fake.pages[0]
        self.assertEqual(path, "/alerts")
        self.assertIn("next: next answered 500", body)
        # The same failure on later runs does not page again.
        self.assertEqual(self.canary()[0], 1)
        self.assertEqual(self.canary()[0], 1)
        self.assertEqual(len(self.fake.pages), 1)
        self.assertNotIn(TOKEN, err + body)

    def test_recovery_rearms_the_page_and_a_new_failure_pages_again(self):
        self.fake.next_status = 500
        self.canary()
        self.fake.next_status = 200
        self.assertEqual(self.canary()[0], 0)
        self.fake.next_status = 500
        self.canary()
        self.assertEqual(len(self.fake.pages), 2)
        self.beat(age_seconds=3600)
        self.canary()
        self.assertEqual(len(self.fake.pages), 3)
        self.assertIn("supervisor heartbeat is", self.fake.pages[2][1])

    def test_an_undelivered_page_is_retried_by_the_next_run(self):
        self.fake.next_status = 500
        code, _ = self.canary("--ntfy-url", "http://127.0.0.1:9")
        self.assertEqual(code, 2)
        self.assertEqual(self.canary()[0], 1)
        self.assertEqual(len(self.fake.pages), 1)

    def stalling_canary(self, stalls, *extra):
        """A canary run whose digest requests wait `stalls` seconds each, then answer at once."""
        self.fake.digest_stalls = list(stalls)
        with mock.patch.object(attention, "pause", lambda seconds: None):
            return self.canary("--probe-timeout", "0.3", *extra)

    def test_a_digest_probe_that_times_out_once_and_then_succeeds_does_not_page(self):
        code, err = self.stalling_canary([1.0])
        self.assertEqual(code, 0)
        self.assertEqual(self.fake.pages, [])
        self.assertEqual(len(self.fake.digest_queries), 2)
        self.assertIn("digest request failed (TimeoutError); retry 1 of 2", err)
        self.assertNotIn("probe failed", err)

    def test_a_digest_probe_that_keeps_timing_out_pages_after_the_bounded_retries(self):
        code, err = self.stalling_canary([1.0] * 5)
        self.assertEqual(code, 1)
        self.assertEqual(len(self.fake.digest_queries), 3)
        self.assertEqual(len(self.fake.pages), 1)
        self.assertIn("digest: digest probe failed (", self.fake.pages[0][1])
        self.assertIn("retry 2 of 2", err)

    def test_the_number_of_probe_attempts_is_a_setting(self):
        code, _ = self.stalling_canary([1.0] * 5, "--probe-attempts", "1")
        self.assertEqual((code, len(self.fake.digest_queries)), (1, 1))
        self.fake.digest_queries.clear()
        code, _ = self.stalling_canary([1.0] * 5, "--probe-attempts", "5")
        self.assertEqual((code, len(self.fake.digest_queries)), (1, 5))
        with mock.patch.dict(os.environ, {"ATTENTION_PROBE_ATTEMPTS": "4",
                                          "ATTENTION_PROBE_TIMEOUT": "7",
                                          "ATTENTION_DIGEST_BUDGET": "2"}):
            args = attention.parse(["canary", "--ntfy-topic", "t"])
        self.assertEqual((args.probe_attempts, args.probe_timeout, args.digest_budget), (4, 7, 2))

    def test_a_connection_reset_is_retried_but_an_http_error_status_is_not(self):
        calls = []
        real_fetch = attention.fetch

        def reset_once(url, token=None, timeout=15.0):
            calls.append(url)
            if len(calls) == 1:
                raise ConnectionResetError()
            return real_fetch(url, token, timeout)
        with mock.patch.object(attention, "fetch", reset_once), \
                mock.patch.object(attention, "pause", lambda seconds: None):
            self.assertEqual(self.canary()[0], 0)
        self.assertGreater(len(calls), 1)
        self.fake.next_status = 500
        self.fake.digest_queries.clear()
        code, _ = self.canary()
        self.assertEqual(code, 1)
        self.assertEqual(len(self.fake.digest_queries), 1)

    def test_a_slow_digest_over_the_budget_is_logged_with_its_time_and_does_not_page(self):
        code, err = self.stalling_canary([0.4], "--digest-budget", "0.1", "--probe-timeout", "5")
        self.assertEqual(code, 0)
        self.assertEqual(self.fake.pages, [])
        match = re.search(r"canary: digest request took (\d+\.\d)s \(budget 0s\)", err)
        self.assertIsNotNone(match, err)
        self.assertGreaterEqual(float(match.group(1)), 0.4)

    def test_a_fast_digest_and_a_turned_off_budget_log_nothing(self):
        self.assertNotIn("digest request took", self.canary()[1])
        code, err = self.stalling_canary([0.2], "--digest-budget", "0", "--probe-timeout", "5")
        self.assertEqual(code, 0)
        self.assertNotIn("digest request took", err)

    def test_hri_over_the_limit_fails_the_canary(self):
        self.assertEqual(self.canary("--max-hri", "2")[0], 0)
        self.assertEqual(self.canary("--max-hri", "1")[0], 1)
        self.assertIn("2 human-required interventions", self.fake.pages[0][1])

    def test_the_digest_lists_proceeded_decisions_and_hri(self):
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            code = attention.main(["digest", "--url", self.fake.url, "--project", "p",
                                   "--token-file", str(self.token)])
        self.assertEqual(code, 0)
        text = out.getvalue()
        self.assertIn("Rename the flag? -> Rename", text)
        self.assertIn("Human-required interventions: 2 (1 stalled tasks)", text)
        self.assertIn("affects Rename work (task t1)", text)
        self.assertIn("stalled_task: Stubborn task (task t2)", text)
        self.assertIn("integrator_report: flaky on Flaky work (task t3)", text)
        self.assertNotIn("RAW-LOG", text)
        self.assertNotIn(TOKEN, text)
        self.assertEqual(set(self.fake.coordinator_tokens), {f"Bearer {TOKEN}"})

    def test_the_digest_names_the_limit_that_held_a_task_and_what_releases_it(self):
        held = [{"task_id": "h1", "title": "Run", "held_by_limit": "supervisor_eligible",
                 "human_delivered": False},
                {"task_id": "h2", "title": "Ship", "held_by_limit": "human_delivered",
                 "human_delivered": True},
                # An older service names no limit.
                {"task_id": "h3", "title": "Old"}]
        text = attention.render_digest({
            "window_hours": 24, "until": "now", "proceeded_decisions": [],
            "pending_reversible_decisions": [], "held_agent_tasks": held,
            "hri": {"count": 0, "stalled_tasks": 0, "items": []}})
        self.assertIn("  - Run (task h1; held by the supervisor-eligible limit; "
                      "admitted when a new week has room, or edit it to release it)", text)
        self.assertIn("  - Ship (task h2; held by the human-delivered limit; "
                      "edit it to release it)", text)
        self.assertIn("  - Old (task h3; edit it to release it)", text)

    def test_the_emailed_digest_carries_the_ack_link_and_the_printed_one_does_not(self):
        sent = []

        class Smtp:
            def __init__(self, host, port, timeout):
                pass

            def __enter__(self):
                return self

            def __exit__(self, *exc):
                return False

            def send_message(self, message):
                sent.append(message)

        out = io.StringIO()
        with mock.patch.object(attention.smtplib, "SMTP", Smtp), contextlib.redirect_stdout(out):
            attention.main(["digest", "--url", self.fake.url, "--project", "p",
                            "--token-file", str(self.token), "--mail-to", "me@example.org",
                            "--smtp-host", "localhost"])
        self.assertEqual(len(sent), 1)
        self.assertIn(ACK_URL, sent[0].get_content())
        self.assertNotIn(ACK_URL, out.getvalue())
        self.assertIn("ack_link=true", self.fake.digest_queries[0])
        # Without mail the digest asks for no link.
        with contextlib.redirect_stdout(io.StringIO()):
            attention.main(["digest", "--url", self.fake.url, "--project", "p",
                            "--token-file", str(self.token)])
        self.assertNotIn("ack_link", self.fake.digest_queries[1])

    def test_a_digest_sent_without_a_link_still_mails_and_says_how_to_get_one(self):
        sent = []

        class Smtp:
            def __init__(self, host, port, timeout):
                pass

            def __enter__(self):
                return self

            def __exit__(self, *exc):
                return False

            def send_message(self, message):
                sent.append(message)

        err = io.StringIO()
        with mock.patch.object(attention.smtplib, "SMTP", Smtp), \
                mock.patch.object(self.fake, "withhold_ack_link", True), \
                contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(err):
            attention.main(["digest", "--url", self.fake.url, "--project", "p",
                            "--token-file", str(self.token), "--mail-to", "me@example.org",
                            "--smtp-host", "localhost"])
        self.assertEqual(len(sent), 1)
        self.assertNotIn(ACK_URL, sent[0].get_content())
        self.assertIn("designate-digest-sender", err.getvalue())

    def neglect_canary(self, clock, day, *extra):
        """One canary run on `day` of a fake clock that starts at START."""
        clock[0] = START + day * DAY
        self.heartbeat.write_text(json.dumps({"at_ms": int(clock[0] * 1000)}))
        return self.canary(*extra)[0]

    def read_at(self, day):
        stamp = datetime.fromtimestamp(START + day * DAY, timezone.utc)
        self.fake.last_read_at = stamp.strftime("%Y-%m-%dT%H:%M:%S.000Z")

    def test_a_digest_unread_for_more_than_n_days_pages_once_and_a_read_rearms_it(self):
        clock = [START]
        with mock.patch.object(attention, "now", lambda: clock[0]):
            self.read_at(0)
            self.assertEqual(self.neglect_canary(clock, 0), 0)
            self.assertEqual(self.neglect_canary(clock, 2), 0)
            self.assertEqual(self.fake.pages, [], "no page on day 2")
            self.assertEqual(self.neglect_canary(clock, 4), 1)
            self.assertEqual(len(self.fake.pages), 1, "one page on day 4")
            self.assertIn("digest: digest unread for 4 days (limit 3)", self.fake.pages[0][1])
            self.assertEqual(self.neglect_canary(clock, 5), 1)
            self.assertEqual(len(self.fake.pages), 1, "no repeat page on day 5")
            # A read re-arms the page, but only another lapse of N days pages again.
            self.read_at(5)
            self.assertEqual(self.neglect_canary(clock, 5), 0)
            self.assertEqual(self.neglect_canary(clock, 7), 0)
            self.assertEqual(len(self.fake.pages), 1)
            self.assertEqual(self.neglect_canary(clock, 9), 1)
            self.assertEqual(len(self.fake.pages), 2)
            self.assertEqual(self.neglect_canary(clock, 10), 1)
            self.assertEqual(len(self.fake.pages), 2)

    def test_a_digest_never_read_counts_from_the_first_canary_run(self):
        clock = [START]
        with mock.patch.object(attention, "now", lambda: clock[0]):
            self.assertEqual(self.neglect_canary(clock, 0), 0)
            self.assertEqual(self.neglect_canary(clock, 2), 0)
            self.assertEqual(self.neglect_canary(clock, 4), 1)
            self.assertEqual(self.neglect_canary(clock, 5), 1)
            self.assertEqual(len(self.fake.pages), 1)

    def test_the_neglect_limit_is_a_setting_and_zero_turns_it_off(self):
        clock = [START]
        with mock.patch.object(attention, "now", lambda: clock[0]):
            self.read_at(0)
            self.assertEqual(self.neglect_canary(clock, 2, "--neglect-days", "1"), 1)
            self.assertEqual(self.neglect_canary(clock, 30, "--neglect-days", "0"), 0)
        self.assertEqual(len(self.fake.pages), 1)
        with mock.patch.dict(os.environ, clear=True):
            self.assertEqual(attention.parse(["canary", "--ntfy-topic", "t"]).neglect_days, 3)
        with mock.patch.dict(os.environ, {"ATTENTION_NEGLECT_DAYS": "5"}):
            self.assertEqual(attention.parse(["canary", "--ntfy-topic", "t"]).neglect_days, 5)

    def block(self, opened_minute=0, report="r1", check="audit", **details):
        """Opens a blocking fix_target report created at `opened_minute` on the fake clock."""
        stamp = datetime.fromtimestamp(START + opened_minute * 60, timezone.utc)
        self.fake.reports = [r for r in self.fake.reports if r["id"] != report] + [{
            "id": report, "kind": "fix_target", "resolved_at": None,
            "created_at": stamp.strftime("%Y-%m-%dT%H:%M:%S.000Z"),
            "details": {"verdict": "target_failing", "blocks_subject": True, "x": "a" * 40,
                        "check_name": check, "target_branch": "main", **details}}]

    def wait_behind(self, report, *tasks):
        for task in tasks:
            self.fake.tasks.append({"id": task, "work_status": "waiting_integration"})
            self.fake.workflows[task] = {"report_id": report}

    def target_canary(self, clock, minute, *extra):
        clock[0] = START + minute * 60
        self.heartbeat.write_text(json.dumps({"at_ms": int(clock[0] * 1000)}))
        return self.canary(*extra)[0]

    def test_a_target_block_below_the_threshold_pages_nobody(self):
        clock = [START]
        with mock.patch.object(attention, "now", lambda: clock[0]):
            self.block()
            self.assertEqual(self.target_canary(clock, 0), 0)
            self.assertEqual(self.target_canary(clock, 30), 0)
        self.assertEqual(self.fake.pages, [])

    def test_a_target_block_above_the_threshold_pages_once_with_the_cause(self):
        clock = [START]
        with mock.patch.object(attention, "now", lambda: clock[0]):
            self.block(check="audit")
            self.wait_behind("r1", "t1", "t2")
            self.wait_behind("other", "t3")
            self.fake.tasks.append({"id": "t4", "work_status": "ready"})
            self.assertEqual(self.target_canary(clock, 0), 0)
            self.assertEqual(self.target_canary(clock, 31), 1)
            self.assertEqual(len(self.fake.pages), 1)
            path, body, title = self.fake.pages[0]
            self.assertEqual((path, title), ("/alerts", "agentc canary failed"))
            for text in ("project p", "aaaaaaaaaaaa", "audit", "2 blocked subjects", "target_failing"):
                self.assertIn(text, body)
            self.assertNotIn("a" * 13, body)
            # Later runs inside the re-page interval stay quiet.
            self.assertEqual(self.target_canary(clock, 45), 1)
            self.assertEqual(self.target_canary(clock, 31 + 359), 1)
            self.assertEqual(len(self.fake.pages), 1)
            self.assertNotIn(TOKEN, body)

    def test_a_persisting_target_block_pages_again_after_the_repage_interval(self):
        clock = [START]
        with mock.patch.object(attention, "now", lambda: clock[0]):
            self.block()
            self.assertEqual(self.target_canary(clock, 40), 1)
            self.assertEqual(self.target_canary(clock, 40 + 359), 1)
            self.assertEqual(len(self.fake.pages), 1)
            self.assertEqual(self.target_canary(clock, 40 + 360), 1)
            self.assertEqual(len(self.fake.pages), 2)
            self.assertEqual(self.target_canary(clock, 40 + 400), 1)
            self.assertEqual(len(self.fake.pages), 2)
            self.assertEqual(self.target_canary(clock, 40 + 360 + 60, "--target-repage-minutes", "60"), 1)
            self.assertEqual(len(self.fake.pages), 3)

    def test_a_second_blocked_target_pages_at_once_and_recovery_is_noted_not_paged(self):
        clock = [START]
        with mock.patch.object(attention, "now", lambda: clock[0]):
            self.block(report="r1", check="audit")
            self.assertEqual(self.target_canary(clock, 40), 1)
            self.block(report="r2", check="clippy")
            self.assertEqual(self.target_canary(clock, 41), 1)
            self.assertEqual(len(self.fake.pages), 2)
            self.assertIn("clippy", self.fake.pages[1][1])
            # r1 is resolved: a note, not a page, and r2 stays quiet.
            self.fake.reports = [r for r in self.fake.reports if r["id"] != "r1"]
            self.assertEqual(self.target_canary(clock, 42), 1)
            self.assertEqual([title for _, _, title in self.fake.pages],
                             ["agentc canary failed", "agentc canary failed", "agentc target recovered"])
            self.assertIn("recovered: project p", self.fake.pages[2][1])
            self.assertIn("audit", self.fake.pages[2][1])
            # r2 recovers too; no further page, one more note, then silence.
            self.fake.reports = []
            self.assertEqual(self.target_canary(clock, 43), 0)
            self.assertEqual(len(self.fake.pages), 4)
            self.assertEqual(self.fake.pages[3][2], "agentc target recovered")
            self.assertEqual(self.target_canary(clock, 44), 0)
            self.assertEqual(len(self.fake.pages), 4)
            # A new block pages as a new failure.
            self.block(opened_minute=44, report="r3")
            self.assertEqual(self.target_canary(clock, 80), 1)
            self.assertEqual(len(self.fake.pages), 5)

    def test_only_open_blocking_fix_target_reports_count(self):
        clock = [START]
        with mock.patch.object(attention, "now", lambda: clock[0]):
            self.block(report="a", blocks_subject=False)
            self.block(report="b", verdict="no_result")
            self.block(report="c")
            self.fake.reports[-1]["resolved_at"] = "2026-10-08T00:00:00.000Z"
            self.block(report="d")
            self.fake.reports[-1]["kind"] = "flaky"
            self.assertEqual(self.target_canary(clock, 600), 0)
            self.block(report="e", verdict="target_unverified")
            self.assertEqual(self.target_canary(clock, 600), 1)
        self.assertEqual(len(self.fake.pages), 1)

    def test_an_undelivered_recovery_note_is_retried_and_a_failed_probe_is_not_a_recovery(self):
        clock = [START]
        with mock.patch.object(attention, "now", lambda: clock[0]):
            self.block()
            self.assertEqual(self.target_canary(clock, 40), 1)
            self.fake.reports = []
            self.assertEqual(self.target_canary(clock, 41, "--ntfy-url", "http://127.0.0.1:9"), 2)
            self.assertEqual(len(self.fake.pages), 1)
            self.assertEqual(self.target_canary(clock, 42), 0)
            self.assertEqual(len(self.fake.pages), 2)
            self.assertEqual(self.target_canary(clock, 43), 0)
            self.assertEqual(len(self.fake.pages), 2)
            # A reports request that fails neither recovers nor re-pages a block.
            self.block()
            self.assertEqual(self.target_canary(clock, 100), 1)
            self.assertEqual(len(self.fake.pages), 3)

            def broken(args, token):
                raise OSError("down")
            with mock.patch.dict(attention.PROBES, {"target": broken}):
                self.assertEqual(self.target_canary(clock, 101), 1)
                self.assertEqual(len(self.fake.pages), 4)
                self.assertIn("target probe failed", self.fake.pages[3][1])
            self.assertEqual(self.target_canary(clock, 102), 1)
            self.assertEqual(len(self.fake.pages), 4, "the block was neither recovered nor re-paged")

    def test_the_target_thresholds_are_settings_and_zero_turns_the_check_off(self):
        clock = [START]
        with mock.patch.object(attention, "now", lambda: clock[0]):
            self.block()
            self.assertEqual(self.target_canary(clock, 10, "--target-block-minutes", "5"), 1)
            self.assertEqual(self.target_canary(clock, 20, "--target-block-minutes", "0"), 0)
        with mock.patch.dict(os.environ, clear=True):
            args = attention.parse(["canary", "--ntfy-topic", "t"])
            self.assertEqual((args.target_block_minutes, args.target_repage_minutes), (30, 360))
        with mock.patch.dict(os.environ, {"ATTENTION_TARGET_BLOCK_MINUTES": "10",
                                          "ATTENTION_TARGET_REPAGE_MINUTES": "90"}):
            args = attention.parse(["canary", "--ntfy-topic", "t"])
            self.assertEqual((args.target_block_minutes, args.target_repage_minutes), (10, 90))

    def test_options_default_from_the_environment_and_flags_win(self):
        env = {"ATTENTION_URL": self.fake.url, "ATTENTION_PROJECT": "p",
               "ATTENTION_TOKEN_FILE": str(self.token), "ATTENTION_HEARTBEAT": str(self.heartbeat),
               "ATTENTION_NTFY_TOPIC": "alerts", "ATTENTION_NTFY_URL": self.fake.ntfy,
               "ATTENTION_MAX_HRI": "", "ATTENTION_SMTP_PORT": "2525"}
        self.fake.next_status = 500
        with mock.patch.dict(os.environ, env):
            with contextlib.redirect_stderr(io.StringIO()):
                self.assertEqual(attention.main(["canary"]), 1)
            args = attention.parse(["digest", "--smtp-port", "26"])
            self.assertEqual((args.url, args.smtp_port), (self.fake.url, 26))
            self.assertIsNone(attention.parse(["canary"]).max_hri)
            self.assertEqual(attention.parse(["digest"]).smtp_port, 2525)
        self.assertEqual(self.fake.pages[0][0], "/alerts")

    def test_the_canary_needs_a_topic_from_a_flag_or_the_environment(self):
        with mock.patch.dict(os.environ, {"ATTENTION_NTFY_TOPIC": ""}):
            with contextlib.redirect_stderr(io.StringIO()), self.assertRaises(SystemExit):
                attention.parse(["canary"])

    def test_code_defaults_name_the_production_service(self):
        with mock.patch.dict(os.environ, clear=True):
            args = attention.parse(["canary", "--ntfy-topic", "t"])
        self.assertEqual(args.url, "https://agents.sithbit.com")
        self.assertEqual(args.token_file, "/etc/agentc/attention-token")
        self.assertEqual(args.heartbeat, "/var/lib/agentc/heartbeat.json")
        self.assertEqual(args.ntfy_url, "https://ntfy.sh")


if __name__ == "__main__":
    unittest.main()
