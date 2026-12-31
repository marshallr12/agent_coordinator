#!/usr/bin/env python3
"""Tests for host-setup.sh: the attention, end-to-end canary and updater
timers, and the sysvinit parts (agentc-run init script and its restart
wrapper, agentc-egress init script, cron jobs run by agentc-cron, quiet hours).

Runs without root or systemd: it sources the script (which then defines its
functions and does nothing else) and checks the unit files it would write, the
environment file and the --uninstall list.
"""
import contextlib
import os
import shutil
import subprocess
import tempfile
import time
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
SCRIPT = HERE / "host-setup.sh"


def bash(code, env=None):
    """Stdout of `code` run in bash after sourcing host-setup.sh."""
    result = subprocess.run(["bash", "-c", f'set -euo pipefail; source "$1"; {code}', "bash", str(SCRIPT)],
                            capture_output=True, text=True, env=env)
    assert result.returncode == 0, result.stderr
    return result.stdout


def parse_unit(text):
    """{section: {key: value}} for a simple systemd unit."""
    sections, current = {}, None
    for line in text.splitlines():
        if line.startswith("[") and line.endswith("]"):
            current = sections.setdefault(line[1:-1], {})
        elif "=" in line:
            key, _, value = line.partition("=")
            current[key] = value
    return sections


class AttentionUnits(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.dir = Path(self.tmp.name)

    def units(self):
        bash(f'write_attention_units "{self.dir}"')
        return {p.name: p.read_text() for p in sorted(self.dir.iterdir())}

    def test_four_units_are_written(self):
        self.assertEqual(sorted(self.units()), [
            "agentc-canary.service", "agentc-canary.timer",
            "agentc-digest.service", "agentc-digest.timer"])

    def test_services_run_attention_py_from_the_environment_file(self):
        units = self.units()
        for name, command in (("canary", "canary"), ("digest", "digest")):
            service = parse_unit(units[f"agentc-{name}.service"])
            self.assertEqual(service["Service"]["Type"], "oneshot")
            self.assertEqual(service["Service"]["EnvironmentFile"], "/etc/agentc/attention.env")
            self.assertEqual(service["Service"]["ExecStart"],
                             f"/usr/bin/python3 -I /opt/agentc/bin/attention.py {command}")
            self.assertEqual(service["Service"]["ProtectSystem"], "strict")
            self.assertEqual(service["Service"]["NoNewPrivileges"], "yes")
            self.assertEqual(service["Service"]["ReadWritePaths"], "/var/lib/agentc")

    def test_the_canary_runs_every_ten_minutes_and_the_digest_daily(self):
        units = self.units()
        canary = parse_unit(units["agentc-canary.timer"])
        self.assertEqual(canary["Timer"]["OnUnitActiveSec"], "10min")
        digest = parse_unit(units["agentc-digest.timer"])
        self.assertEqual(digest["Timer"]["OnCalendar"], "daily")
        self.assertEqual(digest["Timer"]["Persistent"], "true")
        for text in (units["agentc-canary.timer"], units["agentc-digest.timer"]):
            self.assertEqual(parse_unit(text)["Install"]["WantedBy"], "timers.target")

    def test_schedules_can_be_overridden_when_the_script_runs(self):
        env = {"PATH": "/usr/bin:/bin", "CANARY_INTERVAL": "5min", "DIGEST_CALENDAR": "*-*-* 07:30:00"}
        self.assertIn("OnUnitActiveSec=5min", bash("attention_canary_timer", env))
        self.assertIn("OnCalendar=*-*-* 07:30:00", bash("attention_digest_timer", env))

    def test_the_environment_file_comments_defaults_and_asks_only_for_owner_values(self):
        lines = bash("attention_env_file").splitlines()
        active = [line for line in lines if line and not line.startswith("#")]
        self.assertEqual(active, ["ATTENTION_NTFY_TOPIC=", "ATTENTION_SMTP_HOST=", "ATTENTION_MAIL_TO="])
        for name in ("URL", "PROJECT", "TOKEN_FILE", "HEARTBEAT", "HEARTBEAT_MAX_AGE", "NTFY_URL",
                     "STATE", "MAX_HRI", "HOURS", "NEGLECT_DAYS", "TARGET_BLOCK_MINUTES",
                     "TARGET_REPAGE_MINUTES", "PROBE_ATTEMPTS", "PROBE_TIMEOUT",
                     "DIGEST_BUDGET", "SMTP_PORT", "MAIL_FROM", "SMTP_TLS", "SMTP_USER",
                     "SMTP_PASSWORD_FILE"):
            self.assertTrue(any(line.startswith(f"# ATTENTION_{name}=") for line in lines), name)
        self.assertIn("# ATTENTION_TOKEN_FILE=/etc/agentc/attention-token", lines)
        self.assertIn("# ATTENTION_SMTP_TLS=starttls", " ".join(lines))
        self.assertIn("-o root -g root -m 0400", "\n".join(lines))

    def test_every_environment_variable_names_a_default_in_attention_py(self):
        source = (HERE / "attention.py").read_text()
        for line in bash("attention_env_file").splitlines():
            name = line.lstrip("# ").split("=")[0]
            if name.startswith("ATTENTION_"):
                self.assertIn(f'"{name}"', source)

    def test_uninstall_removes_units_environment_file_and_script(self):
        paths = bash("attention_paths").splitlines()
        for path in ("/etc/systemd/system/agentc-canary.service", "/etc/systemd/system/agentc-canary.timer",
                     "/etc/systemd/system/agentc-digest.service", "/etc/systemd/system/agentc-digest.timer",
                     "/etc/agentc/attention.env", "/opt/agentc/bin/attention.py"):
            self.assertIn(path, paths)
        # The owner's token is never in the list; uninstall hands it back to root.
        self.assertNotIn("/etc/agentc/attention-token", paths)

    def test_remove_attention_deletes_what_was_installed_and_keeps_the_token(self):
        root = self.dir
        (root / "units").mkdir(); (root / "etc").mkdir(); (root / "bin").mkdir(); (root / "state").mkdir()
        # has_systemd is stubbed false so no systemctl runs; ownership changes need root, so the
        # token is checked only by its survival.
        out = bash(f"""
          UNIT_DIR={root}/units ATTENTION_ENV={root}/etc/attention.env ATTENTION_SCRIPT={root}/bin/attention.py
          STATE={root}/state ATTENTION_TOKEN={root}/etc/attention-token
          has_systemd() {{ false; }}
          write_attention_units "$UNIT_DIR"
          attention_env_file > "$ATTENTION_ENV"; touch "$ATTENTION_SCRIPT" "$ATTENTION_TOKEN" "$STATE/canary-state.json"
          chown() {{ :; }}
          remove_attention
        """)
        self.assertEqual(sorted(p.name for p in root.rglob("*") if p.is_file()), ["attention-token"])
        self.assertIn("kept", out)

    def test_uninstall_calls_remove_attention_and_it_removes_the_listed_paths(self):
        uninstall = bash("declare -f uninstall")
        self.assertIn("remove_attention", uninstall)
        self.assertLess(uninstall.index("remove_attention"), uninstall.index("retire_account"))
        removal = bash("declare -f remove_attention")
        self.assertIn("attention_paths", removal)
        self.assertIn("disable --now", removal)

    def test_install_runs_after_the_run_unit_and_only_enables_ready_timers(self):
        main = bash("declare -f main")
        self.assertLess(main.index("install_run_unit"), main.index("install_attention"))
        ready = bash("declare -f attention_ready")
        self.assertIn("ATTENTION_NTFY_TOPIC", ready)

    def secure_token(self, mode=None):
        """Runs secure_attention_token on a temporary token; returns (mode, chown calls)."""
        token = self.dir / "attention-token"
        token.unlink(missing_ok=True)
        if mode is not None:
            token.write_text("token\n")
            token.chmod(mode)
        # Ownership changes need root, so chown is recorded and owned_by_root is stubbed true.
        out = bash(f"""
          ATTENTION_TOKEN={token}
          owned_by_root() {{ true; }}
          chown() {{ echo "chown $*" >&2; }}
          secure_attention_token
          [ ! -e "$ATTENTION_TOKEN" ] || stat -c %a -- "$ATTENTION_TOKEN"
        """)
        return out.strip()

    def test_the_token_is_held_root_root_0400(self):
        secure = bash("declare -f secure_attention_token")
        self.assertIn("chown root:root", secure)
        self.assertNotIn("0440", secure)
        self.assertNotIn("agentc-impl", bash("declare -f secure_attention_token attention_token_note"))

    def test_a_fresh_install_keeps_the_token_0400_and_a_missing_one_is_left_alone(self):
        self.assertEqual(self.secure_token(None), "")
        self.assertFalse((self.dir / "attention-token").exists())
        self.assertEqual(self.secure_token(0o400), "400")

    def test_a_preexisting_0440_group_readable_token_is_tightened(self):
        for mode in (0o440, 0o444, 0o640):
            self.assertEqual(self.secure_token(mode), "400")

    def test_the_token_is_installed_with_chown_to_root_root(self):
        token = self.dir / "attention-token"
        token.write_text("token\n")
        result = subprocess.run(["bash", "-c", f"""set -euo pipefail; source "$1"
          ATTENTION_TOKEN={token}; owned_by_root() {{ true; }}
          chown() {{ echo "chown $*"; }}
          secure_attention_token""", "bash", str(SCRIPT)], capture_output=True, text=True, check=True)
        self.assertEqual(result.stdout.strip(), f"chown root:root -- {token}")

    def test_the_token_note_prints_the_root_root_0400_install_command(self):
        note = bash("attention_token_note")
        self.assertIn("sudo install -o root -g root -m 0400 /dev/stdin /etc/agentc/attention-token", note)
        self.assertNotIn("0440", note)
        self.assertIn("designate-digest-sender", note)
        self.assertNotIn("agentc-impl", note)

    def test_the_units_run_as_root_so_they_still_read_the_token(self):
        for name, text in self.units().items():
            if name.endswith(".service"):
                self.assertNotIn("User=", text)

    def test_the_containment_suite_checks_roles_cannot_read_the_token(self):
        suite = (HERE / "containment-suite.sh").read_text()
        self.assertIn("check_attention_token", suite)
        self.assertIn("agentc-impl: cannot read the attention token", suite)
        self.assertIn("agentc-rev: cannot read the attention token", suite)

    def test_the_script_parses(self):
        subprocess.run(["bash", "-n", str(SCRIPT)], check=True)

    def test_each_role_gets_generated_instructions_not_an_empty_claude_md(self):
        body = SCRIPT.read_text().split("install_seeds() {", 1)[1].split("\n}\n", 1)[0]
        generated = 'agentc-supervisor" instructions --role "$name" > "$temp"'
        install = 'mv -fT -- "$temp" "$path/CLAUDE.md"'
        self.assertIn(generated, body)
        self.assertLess(body.index(generated), body.index(install))
        self.assertEqual(body.count("mktemp"), 3)  # settings, CLAUDE.md, Cargo seed


class CanaryProject(unittest.TestCase):
    """The second project binding's host side: its mirror and its config template."""

    def test_the_mirror_is_only_kept_for_a_host_that_names_a_canary_repository(self):
        with tempfile.TemporaryDirectory() as state:
            env = {"PATH": "/usr/bin:/bin", "STATE": state}
            self.assertEqual(bash("STATE=" + state + "; refresh_canary_mirror", env), "")
            self.assertEqual(list(Path(state).iterdir()), [])

    def test_the_config_template_shows_the_second_binding_and_its_push_configuration(self):
        text = SCRIPT.read_text()
        for line in ("# [run.canary_binding]", "# service_url = ", "# project_id = ", "# mirror = ",
                     "# [push_helper.project_configs]"):
            self.assertIn(line, text)
        self.assertIn("mirror-canary.git", text.split("remove_own_paths() {")[1])  # uninstall removes it


class E2EUnits(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.dir = Path(self.tmp.name)

    def units(self):
        bash(f'write_e2e_units "{self.dir}"')
        return {p.name: p.read_text() for p in sorted(self.dir.iterdir())}

    def test_two_unit_templates_are_written(self):
        self.assertEqual(sorted(self.units()), ["agentc-e2e-canary@.service", "agentc-e2e-canary@.timer"])

    def test_the_service_runs_one_harness_per_instance_under_a_shared_lock(self):
        service = parse_unit(self.units()["agentc-e2e-canary@.service"])["Service"]
        self.assertEqual(service["Type"], "oneshot")
        self.assertEqual(service["EnvironmentFile"], "/etc/agentc/e2e-canary.env")
        self.assertEqual(service["ExecStart"], "/usr/bin/flock /var/lib/agentc/locks/e2e-canary.lock "
                         "/usr/bin/python3 -I /opt/agentc/bin/e2e-canary.py --harness %i")
        self.assertEqual(service["ProtectSystem"], "strict")
        self.assertEqual(service["NoNewPrivileges"], "yes")
        self.assertEqual(service["ReadWritePaths"], "/var/lib/agentc")

    def test_the_timer_is_daily_and_persistent_by_default_and_overridable(self):
        timer = parse_unit(self.units()["agentc-e2e-canary@.timer"])
        self.assertEqual(timer["Timer"]["OnCalendar"], "daily")
        self.assertEqual(timer["Timer"]["Persistent"], "true")
        self.assertEqual(timer["Install"]["WantedBy"], "timers.target")
        env = {"PATH": "/usr/bin:/bin", "E2E_CALENDAR": "*-*-* 03:00:00"}
        self.assertIn("OnCalendar=*-*-* 03:00:00", bash("e2e_timer", env))

    def test_the_environment_file_asks_only_for_owner_values_and_names_code_defaults(self):
        lines = bash("e2e_env_file").splitlines()
        active = [line for line in lines if line and not line.startswith("#")]
        self.assertEqual(active, ["E2E_PROJECT=", "E2E_NTFY_TOPIC="])
        for name in ("HARNESSES", "URL", "TOKEN_FILE", "NTFY_URL", "PRIORITY", "TIMEOUT_MINUTES",
                     "POLL_SECONDS", "RESULTS", "LEDGER", "HOST"):
            self.assertTrue(any(line.startswith(f"# E2E_{name}=") for line in lines), name)
        self.assertIn("# E2E_TOKEN_FILE=/etc/agentc/e2e-canary-token", lines)
        self.assertTrue(any(line.startswith("# E2E_PRIORITY=0 ") for line in lines))  # the in-code default

    def test_every_environment_variable_names_a_default_in_e2e_canary_py(self):
        source = (HERE / "e2e-canary.py").read_text()
        for line in bash("e2e_env_file").splitlines():
            name = line.lstrip("# ").split("=")[0]
            # E2E_HARNESSES is read by host-setup.sh itself, to pick the timers.
            if name.startswith("E2E_") and name != "E2E_HARNESSES":
                self.assertIn(f'"{name}"', source)

    def test_harnesses_default_to_claude_and_unknown_ones_are_ignored(self):
        env_file = self.dir / "e2e.env"
        self.assertEqual(bash(f'E2E_ENV={env_file}; e2e_harnesses').split(), ["claude"])
        env_file.write_text("E2E_HARNESSES=\n")
        self.assertEqual(bash(f'E2E_ENV={env_file}; e2e_harnesses').split(), ["claude"])
        env_file.write_text("E2E_PROJECT=p\nE2E_HARNESSES=codex, claude gemini\n")
        self.assertEqual(bash(f'E2E_ENV={env_file}; e2e_harnesses 2>/dev/null').split(), ["codex", "claude"])

    def test_the_timers_are_ready_only_with_token_project_and_topic(self):
        def ready(env_text, token=True):
            env_file, token_file = self.dir / "e2e.env", self.dir / "token"
            env_file.write_text(env_text)
            token_file.unlink(missing_ok=True)
            if token:
                token_file.write_text("t")
            result = subprocess.run(["bash", "-c", f'source "$1"; E2E_ENV={env_file}; E2E_TOKEN={token_file}; e2e_ready',
                                     "bash", str(SCRIPT)], capture_output=True)
            return result.returncode == 0
        self.assertTrue(ready("E2E_PROJECT=p\nE2E_NTFY_TOPIC=t\n"))
        self.assertFalse(ready("E2E_PROJECT=p\nE2E_NTFY_TOPIC=t\n", token=False))
        self.assertFalse(ready("E2E_PROJECT=\nE2E_NTFY_TOPIC=t\n"))
        self.assertFalse(ready("E2E_PROJECT=p\nE2E_NTFY_TOPIC=\n"))

    def test_uninstall_removes_units_environment_file_and_script_but_keeps_token_and_results(self):
        paths = bash("e2e_paths").splitlines()
        for path in ("/etc/systemd/system/agentc-e2e-canary@.service", "/etc/systemd/system/agentc-e2e-canary@.timer",
                     "/etc/agentc/e2e-canary.env", "/opt/agentc/bin/e2e-canary.py"):
            self.assertIn(path, paths)
        self.assertNotIn("/etc/agentc/e2e-canary-token", paths)
        self.assertNotIn("/var/lib/agentc/e2e-canary.jsonl", paths)
        uninstall = bash("declare -f uninstall")
        self.assertLess(uninstall.index("remove_e2e"), uninstall.index("retire_account"))

    def test_remove_e2e_deletes_what_was_installed_and_keeps_token_and_results(self):
        root = self.dir
        for name in ("units", "etc", "bin", "state"):
            (root / name).mkdir()
        bash(f"""
          UNIT_DIR={root}/units E2E_ENV={root}/etc/e2e.env E2E_SCRIPT={root}/bin/e2e-canary.py
          STATE={root}/state LOCKS={root}/state/locks E2E_TOKEN={root}/etc/token
          mkdir "$LOCKS"
          has_systemd() {{ false; }}
          write_e2e_units "$UNIT_DIR"
          e2e_env_file > "$E2E_ENV"; touch "$E2E_SCRIPT" "$E2E_TOKEN" "$STATE/e2e-canary.jsonl" "$LOCKS/e2e-canary.lock"
          remove_e2e
        """)
        self.assertEqual(sorted(p.name for p in root.rglob("*") if p.is_file()), ["e2e-canary.jsonl", "token"])

    def test_install_runs_after_attention_and_only_enables_configured_ready_harnesses(self):
        main = bash("declare -f main")
        self.assertLess(main.index("install_attention"), main.index("install_e2e"))
        install = bash("declare -f install_e2e")
        self.assertIn("e2e_ready", install)
        self.assertIn("e2e_harnesses", install)
        self.assertIn("enable --now", install)

    def test_the_token_is_adopted_only_when_root_owned_and_held_root_only(self):
        secure = bash("declare -f secure_e2e_token")
        self.assertIn("owned_by_root", secure)
        self.assertIn("chmod 0400", secure)


class UpdaterUnits(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.dir = Path(self.tmp.name)

    def units(self):
        bash(f'write_update_units "{self.dir}"')
        return {p.name: p.read_text() for p in sorted(self.dir.iterdir())}

    def test_a_service_and_a_timer_are_written(self):
        self.assertEqual(sorted(self.units()), ["agentc-update.service", "agentc-update.timer"])

    def test_the_service_runs_the_updater_as_root_with_both_environment_files(self):
        service = parse_unit(self.units()["agentc-update.service"])["Service"]
        self.assertEqual(service["Type"], "oneshot")
        self.assertEqual(service["ExecStart"], "/usr/bin/python3 -I /opt/agentc/bin/agentc-update")
        self.assertNotIn("User", service)
        # Root-owned, but not sandboxed: it replaces files under /opt and /etc and runs the suite.
        self.assertNotIn("ProtectSystem", service)
        self.assertNotIn("NoNewPrivileges", service)
        text = self.units()["agentc-update.service"]
        self.assertIn("EnvironmentFile=-/etc/agentc/e2e-canary.env", text)
        self.assertIn("EnvironmentFile=-/etc/agentc/update.env", text)

    def test_the_timer_is_daily_persistent_and_overridable(self):
        timer = parse_unit(self.units()["agentc-update.timer"])
        self.assertEqual(timer["Timer"]["OnCalendar"], "daily")
        self.assertEqual(timer["Timer"]["Persistent"], "true")
        self.assertEqual(timer["Install"]["WantedBy"], "timers.target")
        env = {"PATH": "/usr/bin:/bin", "UPDATE_CALENDAR": "Sun *-*-* 04:00:00"}
        self.assertIn("OnCalendar=Sun *-*-* 04:00:00", bash("update_timer", env))

    def test_every_environment_variable_names_a_default_in_agentc_update_py(self):
        source = (HERE / "agentc-update.py").read_text()
        names = []
        for line in bash("update_env_file").splitlines():
            name = line.lstrip("# ").split("=")[0]
            if name.startswith("UPDATE_"):
                names.append(name)
                self.assertIn(f'"{name}"', source)
        self.assertIn("UPDATE_REPO", names)
        # Nothing is active: every setting has a code default.
        self.assertEqual([l for l in bash("update_env_file").splitlines() if l and not l.startswith("#")], [])

    def test_the_updater_shares_the_canary_lock_and_paths_of_the_host(self):
        source = (HERE / "agentc-update.py").read_text()
        self.assertIn('self.lock_dir / "e2e-canary.lock"', source)
        self.assertIn('self.state_dir / "locks"', source)
        self.assertIn("/var/lib/agentc/locks/e2e-canary.lock", bash("e2e_service"))
        self.assertIn('DEFAULT_PREFIX = "/opt/agentc"', source)
        self.assertIn('DEFAULT_ETC = "/etc/agentc"', source)

    def test_uninstall_removes_the_updater_but_keeps_its_results(self):
        paths = bash("update_paths").splitlines()
        for path in ("/etc/systemd/system/agentc-update.service", "/etc/systemd/system/agentc-update.timer",
                     "/etc/agentc/update.env", "/opt/agentc/bin/agentc-update", "/var/lib/agentc/update-state.json",
                     "/var/lib/agentc/locks/update.lock"):
            self.assertIn(path, paths)
        self.assertNotIn("/var/lib/agentc/update.jsonl", paths)
        uninstall = bash("declare -f uninstall")
        self.assertLess(uninstall.index("remove_update"), uninstall.index("retire_account"))
        self.assertLess(uninstall.index("remove_service agentc-run"), uninstall.index("remove_update"))

    def test_remove_update_deletes_what_was_installed_and_keeps_the_results(self):
        root = self.dir
        for name in ("units", "etc", "bin", "state", "prefix/releases/1.0.0"):
            (root / name).mkdir(parents=True)
        out = bash(f"""
          UNIT_DIR={root}/units UPDATE_ENV={root}/etc/update.env UPDATE_SCRIPT={root}/bin/agentc-update
          STATE={root}/state LOCKS={root}/state/locks PREFIX={root}/prefix
          mkdir "$LOCKS"
          has_systemd() {{ false; }}
          write_update_units "$UNIT_DIR"
          update_env_file > "$UPDATE_ENV"; touch "$UPDATE_SCRIPT" "$STATE/update-state.json" "$LOCKS/update.lock" "$STATE/update.jsonl"
          touch "$PREFIX/releases/1.0.0/marker"
          remove_update
        """)
        self.assertEqual(sorted(p.name for p in root.rglob("*") if p.is_file()), ["update.jsonl"])
        self.assertFalse((root / "prefix/releases").exists())
        self.assertIn("kept", out)

    def test_install_runs_after_the_canary_and_enables_the_timer_only_when_the_canary_is_ready(self):
        main = bash("declare -f main")
        self.assertLess(main.index("install_e2e"), main.index("install_update"))
        install = bash("declare -f install_update")
        self.assertIn("e2e_ready", install)
        self.assertIn("UPDATE_TIMER", install)
        self.assertIn("enable --now", install)

    def test_next_steps_describe_the_updater(self):
        self.assertIn("update_note", bash("declare -f next_steps"))
        note = bash("update_note")
        self.assertIn("--rollback core", note)
        self.assertIn("gh auth login", note)

    def test_the_script_parses(self):
        subprocess.run(["bash", "-n", str(SCRIPT)], check=True)


WRAPPER = HERE / "agentc-run-sysv.sh"
CRON = HERE / "agentc-cron.sh"
QUIET = HERE / "quiet-hours.sh"


def run(args, env=None, timeout=20):
    """CompletedProcess of `args` with captured text output."""
    return subprocess.run(args, capture_output=True, text=True, env=env, timeout=timeout)


class SysvRunScript(unittest.TestCase):
    """The agentc-run LSB script and its install on hosts without systemd."""

    def test_the_script_starts_after_the_firewall_and_proxy_and_parses(self):
        script = bash("run_sysv_script")
        self.assertIn("# Required-Start:    $network $remote_fs agentc-firewall agentc-egress", script)
        self.assertIn("# Required-Stop:     $network $remote_fs agentc-firewall agentc-egress", script)
        with tempfile.NamedTemporaryFile("w", suffix=".sh") as f:
            f.write(script); f.flush()
            subprocess.run(["sh", "-n", f.name], check=True)

    def test_start_runs_the_wrapper_and_every_call_matches_its_process_name(self):
        script = bash("run_sysv_script")
        self.assertIn("exec /opt/agentc/bin/agentc-run-sysv /opt/agentc/bin/agentc-supervisor 30 >>/var/log/agentc-run.log", script)
        self.assertIn("--retry TERM/120/KILL/5", script)
        for action in ("--start --oknodo", "--stop", "--status"):
            line = next(l for l in script.splitlines() if f"start-stop-daemon {action}" in l)
            self.assertIn("--name agentc-run-sysv", line, action)
        # dash's kill rejects "--"; the group is named by its negative pid.
        self.assertIn('kill -KILL "-$group"', script)
        self.assertNotIn("kill -KILL --", script)

    @unittest.skipUnless(Path("/sbin/start-stop-daemon").exists(), "needs start-stop-daemon")
    def test_the_script_drains_kills_the_leftover_group_and_ignores_a_reused_pid(self):
        with tempfile.TemporaryDirectory() as tmp:
            d = Path(tmp)
            initd = self.simulated_init_script(d)
            self.assertEqual(run(["sh", str(initd), "start"]).returncode, 0)
            RunWrapper.wait_for(self, d / "launch")
            self.assertEqual(run(["sh", str(initd), "status"]).returncode, 0)
            self.assertEqual(run(["sh", str(initd), "start"]).returncode, 0, "a second start is not an error")
            self.assertEqual(run(["sh", str(initd), "stop"]).returncode, 0)
            self.assertEqual((d / "drained").read_text(), "drained\n")
            launch = int((d / "launch").read_text())
            RunWrapper.wait_until(self, lambda: not Path(f"/proc/{launch}").exists())
            self.assertNotEqual(run(["sh", str(initd), "status"]).returncode, 0)
            (d / "pid").write_text(f"{os.getpid()}\n")  # a stale pidfile naming another process
            self.assertNotEqual(run(["sh", str(initd), "status"]).returncode, 0)
            run(["sh", str(initd), "stop"])
            self.assertTrue(Path(f"/proc/{os.getpid()}").exists())

    def simulated_init_script(self, d):
        """The real init script with its pidfile and log moved into `d`, running
        the wrapper against a fake loop that drains on SIGTERM and leaves a
        TERM-ignoring child in its process group."""
        (d / "bin").mkdir()
        (d / "agentc-run-sysv").write_text(WRAPPER.read_text())
        (d / "agentc-run-sysv").chmod(0o755)
        fake = d / "bin" / "agentc-supervisor"
        fake.write_text(f"#!/bin/sh\nsh -c 'trap \"\" TERM; echo $$ > {d}/launch; exec sleep 600' &\n"
                        f"trap 'sleep 1; echo drained > {d}/drained; exit 0' TERM\nwhile :; do sleep 0.1; done\n")
        fake.chmod(0o755)
        script = bash(f'PREFIX="{d}"; RUN_WRAPPER="{d}/agentc-run-sysv"; run_sysv_script')
        script = (script.replace("/run/agentc-run.pid", f"{d}/pid").replace("/var/log/agentc-run.log", f"{d}/log")
                  .replace("start-stop-daemon", "/sbin/start-stop-daemon"))
        (d / "initd").write_text(script)
        return d / "initd"

    def test_without_systemd_the_script_is_installed_but_never_enabled_or_started(self):
        self.assertIn("install_run_sysv", bash("declare -f install_run_unit"))
        body = bash("declare -f install_run_sysv")
        self.assertNotIn("update-rc.d", body)
        self.assertNotIn("/etc/init.d/agentc-run start", body)
        self.assertNotIn("service agentc-run", body)
        self.assertIn("update-rc.d agentc-run defaults", bash("has_systemd() { false; }; run_opt_in"))
        self.assertIn("systemctl enable --now agentc-run", bash("has_systemd() { true; }; run_opt_in"))

    def test_uninstall_removes_the_wrapper_and_the_script(self):
        self.assertIn("agentc-run-sysv", bash("declare -f remove_own_paths"))
        self.assertIn("remove_service agentc-run", bash("declare -f uninstall"))


class SysvEgressScript(unittest.TestCase):
    """The agentc-egress LSB script (sysv_script's daemon branch). Its start,
    stop and status match the proxy's account and process name as well as the
    pidfile (D1 of the SysV pid-file audit, task 9a67030f)."""

    def test_every_call_matches_the_account_and_process_name_not_the_binary(self):
        script = bash('sysv_script_text agentc-egress "/opt/agentc/bin/agentc-supervisor egress-proxy" ""')
        for action in ("--start --oknodo", "--stop --oknodo", "--status"):
            line = next(l for l in script.splitlines() if f"start-stop-daemon {action}" in l)
            self.assertIn("--pidfile /run/agentc-egress.pid --user agentc-egress --name agentc-supervis ", line, action)
        self.assertIn("--chuid agentc-egress", script)
        self.assertNotIn("--exec", script)
        self.assertIn("--retry 5 && rm -f /run/agentc-egress.pid ;;", script)
        self.assertIn('restart|force-reload) "$0" stop && "$0" start ;;', script)
        with tempfile.NamedTemporaryFile("w", suffix=".sh") as f:
            f.write(script); f.flush()
            subprocess.run(["sh", "-n", f.name], check=True)

    def test_the_firewall_oneshot_keeps_its_commands_and_nft_status(self):
        script = bash('sysv_script_text agentc-firewall "/usr/sbin/nft -f x" "/usr/sbin/nft delete table inet agentc"')
        self.assertIn("  start) /usr/sbin/nft -f x ;;", script)
        self.assertIn("  stop) /usr/sbin/nft delete table inet agentc ;;", script)
        self.assertIn('restart|force-reload) "$0" stop; "$0" start ;;', script)
        self.assertIn("  status) nft list table inet agentc >/dev/null ;;", script)
        self.assertNotIn("start-stop-daemon", script)
        self.assertIn('sysv_script_text "$@" > "/etc/init.d/$name"', bash("declare -f sysv_script"))

    @unittest.skipUnless(Path("/sbin/start-stop-daemon").exists(), "needs start-stop-daemon")
    def test_a_stale_pidfile_naming_another_process_is_ignored_by_status_start_and_stop(self):
        d = self.tmpdir()
        initd = self.simulated_init_script(d, f"{self.elf_proxy(d)} 600")
        decoy = subprocess.Popen(["sleep", "600"], start_new_session=True)
        self.addCleanup(decoy.wait); self.addCleanup(decoy.kill)
        pidfile = d / "pid"
        pidfile.write_text(f"{decoy.pid}\n")  # a stale pidfile whose pid was handed out again
        self.assertNotEqual(run(["sh", initd, "status"]).returncode, 0)
        self.assertEqual(run(["sh", initd, "stop"]).returncode, 0)
        self.assertIsNone(decoy.poll(), "stop signalled the unrelated process")
        self.assertFalse(pidfile.exists())
        pidfile.write_text(f"{decoy.pid}\n")
        self.assertEqual(run(["sh", initd, "start"]).returncode, 0)
        proxy = self.wait_running(initd, pidfile)
        self.assertNotEqual(proxy, decoy.pid)
        self.assertEqual(run(["sh", initd, "start"]).returncode, 0, "a second start is not an error")
        self.assertEqual(int(pidfile.read_text()), proxy)
        self.assertEqual(run(["sh", initd, "stop"]).returncode, 0)
        RunWrapper.wait_until(self, lambda: not self.alive(proxy))
        self.assertIsNone(decoy.poll(), "the unrelated process outlived every action")

    @unittest.skipUnless(Path("/sbin/start-stop-daemon").exists(), "needs start-stop-daemon")
    def test_stop_still_stops_a_proxy_whose_binary_was_replaced(self):
        d = self.tmpdir()
        binary = self.elf_proxy(d)
        initd = self.simulated_init_script(d, f"{binary} 600")
        self.assertEqual(run(["sh", initd, "start"]).returncode, 0)
        proxy = self.wait_running(initd, d / "pid")
        shutil.copy(binary, d / "replacement")
        os.replace(d / "replacement", binary)  # as host-setup's install does: a new file
        self.assertTrue(os.readlink(f"/proc/{proxy}/exe").endswith(" (deleted)"))
        self.assertEqual(run(["sh", initd, "stop"]).returncode, 0)
        RunWrapper.wait_until(self, lambda: not self.alive(proxy))
        self.assertFalse((d / "pid").exists())

    @unittest.skipUnless(Path("/sbin/start-stop-daemon").exists(), "needs start-stop-daemon")
    def test_stop_and_restart_fail_and_keep_the_pidfile_while_the_proxy_still_runs(self):
        d = self.tmpdir()
        (d / "bin").mkdir()
        fake = d / "bin" / "agentc-supervisor"
        fake.write_text(f"#!/bin/sh\ntrap '' TERM\necho up > {d}/up\nwhile :; do sleep 0.1; done\n")
        fake.chmod(0o755)
        # The schedule is shortened from TERM/5/KILL/5 so that a TERM-ignoring
        # fake outlives it; an unprivileged test cannot make a process survive KILL.
        initd = self.simulated_init_script(d, f"{fake} egress-proxy", retry="TERM/1")
        self.assertEqual(run(["sh", initd, "start"]).returncode, 0)
        proxy = self.wait_running(initd, d / "pid")
        RunWrapper.wait_for(self, d / "up")
        stop = run(["sh", initd, "stop"])
        self.assertEqual(stop.returncode, 2, stop.stdout + stop.stderr)
        self.assertTrue(self.alive(proxy))
        self.assertEqual(int((d / "pid").read_text()), proxy, "the pidfile, the only handle, is kept")
        self.assertNotEqual(run(["sh", initd, "restart"]).returncode, 0)
        self.assertEqual(int((d / "pid").read_text()), proxy, "restart started no second proxy")

    def tmpdir(self):
        """A temporary directory removed after the test."""
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        return Path(tmp.name)

    def elf_proxy(self, d):
        """A real binary named like the proxy (a copy of sleep), so that its
        comm is agentc-supervis and /proc/PID/exe names this file. GNU's sleep
        is preferred: uutils' (Ubuntu 26.04's sleep) picks its utility by the
        name it runs as, so a renamed copy exits at once."""
        (d / "bin").mkdir()
        binary = d / "bin" / "agentc-supervisor"
        shutil.copy(shutil.which("gnusleep") or shutil.which("sleep"), binary)
        subprocess.run([binary, "0"], check=True)  # the copy still sleeps under this name
        return binary

    def simulated_init_script(self, d, start, retry="5"):
        """The real egress init script for `start`, with its pidfile and log
        moved into `d` and this test's own account in place of agentc-egress."""
        user = subprocess.run(["id", "-un"], capture_output=True, text=True, check=True).stdout.strip()
        script = bash(f'sysv_script_text agentc-egress "{start}" ""')
        script = (script.replace("/run/agentc-egress.pid", f"{d}/pid").replace("/var/log/agentc-egress.log", f"{d}/log")
                  .replace("--user agentc-egress ", f"--user {user} ").replace("--chuid agentc-egress ", f"--chuid {user} ")
                  .replace("--retry 5 ", f"--retry {retry} ").replace("start-stop-daemon", "/sbin/start-stop-daemon"))
        self.assertNotIn("agentc-egress.", script)
        (d / "initd").write_text(script)
        (d / "initd").chmod(0o755)  # restart runs "$0" stop && "$0" start, so the script must be executable
        self.addCleanup(lambda: self.kill_proxy(self.recorded(d / "pid")))
        return str(d / "initd")

    def wait_running(self, initd, pidfile):
        """The proxy's pid, once status reports it running (until the started
        shell execs it, the pidfile names a process that does not match)."""
        RunWrapper.wait_until(self, lambda: run(["sh", initd, "status"]).returncode == 0)
        pid = int(pidfile.read_text())
        self.assertEqual(Path(f"/proc/{pid}/comm").read_text(), "agentc-supervis\n")
        self.addCleanup(self.kill_proxy, pid)
        return pid

    @staticmethod
    def alive(pid):
        """True while `pid` exists and is the fake proxy (not yet reaped by init)."""
        try:
            return Path(f"/proc/{pid}/comm").read_text() == "agentc-supervis\n"
        except OSError:
            return False

    @staticmethod
    def recorded(pidfile):
        """The pid that `pidfile` names, or None."""
        try:
            return int(pidfile.read_text())
        except (OSError, ValueError):
            return None

    def kill_proxy(self, pid):
        """Cleanup: kills fake proxy `pid` if it still runs, even when a failed
        test lost its pidfile. It may end by itself after the check."""
        if pid is not None and self.alive(pid):
            with contextlib.suppress(ProcessLookupError):
                os.kill(pid, 9)


class SysvinitCheck(unittest.TestCase):
    """sysvinit-check.sh's preflight, insserv dry run and cleanup against a host
    that has run host-setup (opted in and running), in a temporary root, with
    stub tools and without root."""

    CHECK = HERE / "sysvinit-check.sh"

    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.stubs = Path(tmp.name) / "stubs"
        self.stubs.mkdir()
        self.root = Path(tmp.name) / "root"
        for d in ("etc/init.d", "etc/cron.d", "etc/rc2.d", "run", "var/log"):
            (self.root / d).mkdir(parents=True)
        # What host-setup and an opt-in leave behind, plus a running loop's files.
        self.real = [self.root / "etc/init.d/agentc-run", self.root / "run/agentc-run.pid",
                     self.root / "var/log/agentc-run.log"]
        self.real[0].write_text(bash("run_sysv_script"))
        self.real[1].write_text("4242\n")
        self.real[2].write_text("2026-10-11T00:00:00Z agentc-run: exited 3; restarting in 30s\n")
        (self.root / "etc/rc2.d/S01agentc-run").symlink_to("../init.d/agentc-run")
        for tool in ("start-stop-daemon", "cron"):
            self.stub(tool, "exit 0")
        self.stub("insserv", f'printf "%s\\n" "$*" >> {self.stubs}/insserv.calls\n'
                  'grep -q "^# Provides:          agentc-run-check$" "$2" || exit 1\n'
                  'grep -q "^# Required-Start:.* agentc-firewall agentc-egress$" "$2"')

    def stub(self, name, body):
        path = self.stubs / name
        path.write_text(f"#!/bin/sh\n{body}\n")
        path.chmod(0o755)

    def snapshot(self):
        """Contents, link targets and mtimes of everything belonging to the real loop."""
        out = {}
        for path in self.real + [self.root / "etc/rc2.d/S01agentc-run"]:
            st = path.lstat()
            out[str(path)] = (path.readlink() if path.is_symlink() else path.read_bytes(), st.st_mtime_ns, st.st_ino)
        out["listing"] = sorted(str(p.relative_to(self.root)) for p in self.root.rglob("*"))
        return out

    def run_check(self, code):
        script = (f'set -euo pipefail; source "{self.CHECK}"; PATH="{self.stubs}:$PATH"; '
                  f'id() {{ echo 0; }}; has_systemd() {{ false; }}; INITD_DIR="{self.root}/etc/init.d"; '
                  f'CRON_DIR="{self.root}/etc/cron.d"; T=$(mktemp -d); set_paths; set_temp_paths; {code}')
        return run(["bash", "-c", script])

    def test_it_runs_next_to_the_real_loop_and_leaves_it_untouched(self):
        before = self.snapshot()
        result = self.run_check("preflight; build_fixture; "
                                'case "$PIDFILE $LOG" in "$T"/*" $T"/*) ;; *) exit 9;; esac; '
                                "check_boot_order; cleanup")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("PASS insserv accepts the boot order (dry run)", result.stdout)
        self.assertEqual(self.snapshot(), before)
        # insserv was asked about the fake loop's own script, not the real one.
        self.assertEqual((self.stubs / "insserv.calls").read_text(), f"-n {self.root}/etc/init.d/agentc-run-check\n")

    def test_main_runs_next_to_the_real_loop_in_its_own_order(self):
        """Runs the script's own main, which sets nothing up beforehand, with the
        slow start/stop/cron checks replaced by markers."""
        before = self.snapshot()
        script = (f'set -euo pipefail; source "{self.CHECK}"; PATH="{self.stubs}:$PATH"; '
                  f'id() {{ echo 0; }}; has_systemd() {{ false; }}; INITD_DIR="{self.root}/etc/init.d"; '
                  f'CRON_DIR="{self.root}/etc/cron.d"; TMP_DIR="{self.root}/run"; check_start_and_restart() {{ echo ran-start; }}; '
                  'check_stop() { echo ran-stop; }; check_cron() { echo ran-cron; }; main')
        result = run(["bash", "-c", script])
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("PASS insserv accepts the boot order (dry run)", result.stdout)
        for marker in ("ran-start", "ran-stop", "ran-cron", "sysvinit check: all PASS"):
            self.assertIn(marker, result.stdout)
        self.assertEqual(self.snapshot(), before)

    def test_the_fixture_shares_no_name_pidfile_or_log_with_the_real_loop(self):
        result = self.run_check('preflight; build_fixture; cat "$T/$NAME"; cleanup')
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("# Provides:          agentc-run-check\n", result.stdout)
        self.assertNotIn("agentc-run.pid", result.stdout)
        self.assertNotIn("agentc-run.log", result.stdout)
        self.assertNotIn("Provides:          agentc-run\n", result.stdout)

    def test_it_refuses_only_for_its_own_leftovers_and_deletes_nothing(self):
        leftover = self.root / "etc/init.d/agentc-run-check"
        leftover.write_text("left over")
        before = self.snapshot()
        result = self.run_check("preflight")
        self.assertEqual(result.returncode, 2)
        self.assertIn("agentc-run-check exists", result.stderr)
        self.assertEqual(self.snapshot()["listing"], before["listing"])
        self.assertEqual(leftover.read_text(), "left over")

    def test_it_still_performs_the_four_checks(self):
        text = self.CHECK.read_text()
        for phrase in ("insserv accepts the boot order", "a crash restarts the loop after the delay",
                       "stop let the loop drain", "stop killed the leftover launch in the group",
                       "cron ran agentc-cron with the environment file"):
            self.assertIn(phrase, text)
        for step in ("check_boot_order", "check_start_and_restart", "check_stop", "check_cron"):
            self.assertIn(step, text.split("main() {")[1])

    def test_it_never_names_the_real_loops_paths_outside_comments(self):
        code = [l for l in self.CHECK.read_text().splitlines() if not l.lstrip().startswith("#")]
        for real in ("/run/agentc-run.pid", "/var/log/agentc-run.log", "init.d/agentc-run\n", "/etc/init.d/agentc-run "):
            self.assertFalse(any(real in l + "\n" for l in code), real)

    def test_the_script_parses(self):
        subprocess.run(["bash", "-n", str(self.CHECK)], check=True)


class RunWrapper(unittest.TestCase):
    """agentc-run-sysv against a fake supervisor."""

    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.dir = Path(self.tmp.name)

    def fake(self, body):
        """A fake supervisor whose `run` executes shell `body` in self.dir."""
        path = self.dir / "supervisor"
        path.write_text(f"#!/bin/sh\ncd '{self.dir}'\n{body}\n")
        path.chmod(0o755)
        return str(path)

    def wait_for(self, path, seconds=5):
        """Waits until `path` exists, failing after `seconds`."""
        RunWrapper.wait_until(self, path.exists, seconds)

    def wait_until(self, condition, seconds=5):
        """Waits until `condition()` is true, failing after `seconds`."""
        deadline = time.monotonic() + seconds
        while not condition():
            self.assertLess(time.monotonic(), deadline, "condition never held")
            time.sleep(0.05)

    def test_a_crash_restarts_the_loop_and_a_clean_exit_ends_the_wrapper(self):
        sup = self.fake("n=$(cat runs 2>/dev/null || echo 0); echo $((n+1)) > runs; [ $n -ge 1 ] || exit 3")
        result = run(["sh", str(WRAPPER), sup, "0"])
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual((self.dir / "runs").read_text().strip(), "2")
        self.assertIn("exited 3; restarting in 0s", result.stdout)
        self.assertIn("exited cleanly", result.stdout)

    def test_sigterm_reaches_the_loop_and_the_wrapper_waits_for_its_drain(self):
        sup = self.fake("trap 'sleep 1; echo drained > drained; exit 0' TERM; echo up > up; while :; do sleep 0.1; done")
        proc = subprocess.Popen(["sh", str(WRAPPER), sup, "0"], stdout=subprocess.PIPE, text=True)
        self.wait_for(self.dir / "up")
        proc.terminate()
        out, _ = proc.communicate(timeout=10)
        self.assertEqual(proc.returncode, 0)
        self.assertTrue((self.dir / "drained").exists(), "the wrapper exited before the loop drained")
        self.assertIn("stopped (exit 0)", out)

    def test_sigterm_during_the_restart_delay_stops_without_restarting(self):
        sup = self.fake("echo run >> runs; exit 1")
        proc = subprocess.Popen(["sh", str(WRAPPER), sup, "30"], stdout=subprocess.PIPE, text=True)
        self.wait_for(self.dir / "runs")
        time.sleep(0.3)
        proc.terminate()
        out, _ = proc.communicate(timeout=5)
        self.assertEqual(proc.returncode, 0)
        self.assertEqual((self.dir / "runs").read_text().count("run"), 1)
        self.assertIn("stopped while waiting to restart", out)


class CronJobs(unittest.TestCase):
    """Timers as cron entries on hosts without systemd."""

    READY = "attention_ready() { true; }; e2e_ready() { true; }; e2e_harnesses() { echo claude; echo codex; }; "

    def test_systemd_schedules_translate_to_cron(self):
        cases = {"10min": "*/10 * * * *", "5min": "*/5 * * * *", "2h": "0 */2 * * *", "hourly": "0 * * * *",
                 "daily": "0 0 * * *", "weekly": "0 0 * * 1", "*-*-* 07:30:00": "30 7 * * *", "*-*-* 23:05": "5 23 * * *"}
        for value, cron in cases.items():
            self.assertEqual(bash(f"cron_schedule '{value}'").strip(), cron, value)

    def test_schedules_without_a_cron_form_fail_setup(self):
        for value in ("7min", "0min", "5h", "Mon *-*-* 10:00", "monthly", "soon",
                      "*-*-* 25:00", "*-*-* 02:00 UTC", "*-*-* 02:00,14:00", "*-*-* 7:00"):
            result = run(["bash", "-c", f'source "$1"; cron_schedule "{value}"', "bash", str(SCRIPT)])
            self.assertNotEqual(result.returncode, 0, value)
        result = run(["bash", "-c", 'source "$1"; CANARY_INTERVAL=7min; check_cron_schedules', "bash", str(SCRIPT)])
        self.assertEqual(result.returncode, 1)
        self.assertIn("CANARY_INTERVAL='7min' has no cron form", result.stderr)

    def test_ready_jobs_become_entries_run_by_agentc_cron(self):
        lines = bash(self.READY + "cron_entries").splitlines()
        runner = "root /opt/agentc/bin/agentc-cron --name"
        e2e = "--env /etc/agentc/e2e-canary.env -- /usr/bin/flock /var/lib/agentc/locks/e2e-canary.lock /usr/bin/python3 -I /opt/agentc/bin/e2e-canary.py --harness"
        self.assertEqual(lines, [
            f"*/10 * * * * {runner} canary --env /etc/agentc/attention.env -- /usr/bin/python3 -I /opt/agentc/bin/attention.py canary",
            f"0 0 * * * {runner} digest --env /etc/agentc/attention.env -- /usr/bin/python3 -I /opt/agentc/bin/attention.py digest",
            f"0 0 * * * {runner} e2e-canary-claude {e2e} claude",
            f"0 0 * * * {runner} e2e-canary-codex {e2e} codex",
        ])
        self.assertNotIn("agentc-update", bash(self.READY + "UPDATE_TIMER=1; cron_entries"))

    def test_jobs_that_are_not_ready_get_no_entry(self):
        self.assertEqual(bash("attention_ready() { false; }; e2e_ready() { false; }; cron_entries"), "")
        only_digest = bash('attention_ready() { [ "$1" = agentc-digest ]; }; e2e_ready() { false; }; cron_entries')
        self.assertEqual([line.split(" --name ")[1].split()[0] for line in only_digest.splitlines()], ["digest"])

    def test_systemd_hosts_get_no_cron_file(self):
        out = bash("has_systemd() { true; }; install() { echo INSTALL; }; rm() { echo RM; }; install_cron_jobs")
        self.assertEqual(out, "")

    def test_the_cron_file_sets_a_shell_and_path_and_setup_and_uninstall_wire_it_in(self):
        self.assertIn("SHELL=/bin/sh\nPATH=/usr/sbin:/usr/bin:/sbin:/bin\nLINE\n", bash("cron_file 'LINE'"))
        main = bash("declare -f main")
        self.assertLess(main.index("install_update"), main.index("install_cron_jobs"))
        self.assertLess(main.index("install_cron_jobs"), main.index("install_quiet_hours"))
        self.assertLess(main.index("install_quiet_hours"), main.index("next_steps"))
        uninstall = bash("declare -f uninstall")
        for step in ("remove_cron_jobs", "quiet_hours_off"):
            self.assertIn(step, uninstall)
        self.assertIn('"$CRON_FILE" "$CRON_RUNNER"', bash("declare -f remove_cron_jobs"))


class CronRunner(unittest.TestCase):
    """agentc-cron: environment files, logging and exit status."""

    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.dir = Path(self.tmp.name)
        self.env = {"PATH": "/usr/bin:/bin", "AGENTC_CRON_LOG_DIR": str(self.dir)}

    def cron(self, *args):
        """Runs agentc-cron with `args`, logging into self.dir."""
        return run(["sh", str(CRON), *args], env=self.env)

    def log(self, name):
        """The text of job `name`'s log."""
        return (self.dir / f"agentc-{name}.log").read_text()

    def test_environment_files_load_like_systemd_without_expansion(self):
        envfile = self.dir / "job.env"
        envfile.write_text("# comment\n\nPLAIN=a b c\nQUOTED=\"x y\"\nSINGLE='z'\nLITERAL=$HOME `id`\n"
                           "# COMMENTED=1\nbad-key=1\nLONELY\n  SPACED = trimmed  \nEMPTY=\nLAST=no newline")
        result = self.cron("--name", "job", "--env", str(envfile), "--", "env")
        self.assertEqual(result.returncode, 0)
        log = self.log("job")
        for line in ("PLAIN=a b c", "QUOTED=x y", "SINGLE=z", "LITERAL=$HOME `id`", "SPACED=trimmed",
                     "EMPTY=", "LAST=no newline"):
            self.assertIn(f"\n{line}\n", log, line)
        self.assertNotIn("COMMENTED=", log)
        self.assertNotIn("LONELY=", log)
        self.assertIn("ignoring line", log)

    def test_the_exit_status_is_logged_and_returned(self):
        result = self.cron("--name", "job", "--", "sh", "-c", "echo out; exit 4")
        self.assertEqual(result.returncode, 4)
        log = self.log("job")
        self.assertIn("agentc-job: start: sh -c echo out; exit 4", log)
        self.assertIn("\nout\n", log)
        self.assertIn("agentc-job: exit 4", log)

    def test_a_missing_required_environment_file_fails_and_an_optional_one_is_skipped(self):
        missing = str(self.dir / "absent.env")
        self.assertEqual(self.cron("--name", "job", "--env", missing, "--", "true").returncode, 1)
        self.assertIn("missing environment file", self.log("job"))
        self.assertEqual(self.cron("--name", "opt", "--env-optional", missing, "--", "true").returncode, 0)

    def test_name_must_come_first_and_be_a_plain_word(self):
        for args in ([], ["--", "true"], ["--name", "../x", "--", "true"], ["--name", "", "--", "true"]):
            self.assertEqual(self.cron(*args).returncode, 2, args)
        self.assertEqual(list(self.dir.iterdir()), [])


class QuietHours(unittest.TestCase):
    """agentc-quiet-hours and its install."""

    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.dir = Path(self.tmp.name)
        self.switch = self.dir / "kill-switch"

    def quiet(self, window, now):
        """Applies `window` as if the local time were `now`."""
        return run(["sh", str(QUIET), window, str(self.switch)], env={"PATH": "/usr/bin:/bin", "QUIET_HOURS_NOW": now})

    def install(self, quiet_hours, extra=""):
        """Runs install_quiet_hours with paths in self.dir, a fake install, a
        cron daemon reported present whatever the host has, and shell code
        `extra` run first."""
        setting = "unset QUIET_HOURS" if quiet_hours is None else f"QUIET_HOURS='{quiet_hours}'"
        code = (f'install() {{ local dst="${{@: -1}}" src="${{@: -2:1}}"; cat "$src" > "$dst"; chmod 0755 "$dst"; }}; '
                f'QUIET_SCRIPT="{self.dir}/agentc-quiet-hours"; QUIET_FILE="{self.dir}/cron-quiet"; '
                f'KILL_SWITCH="{self.switch}"; e2e_ready() {{ false; }}; has_cron_daemon() {{ true; }}; {extra}{setting}; install_quiet_hours')
        return run(["bash", "-c", f'set -euo pipefail; source "$1"; {code}', "bash", str(SCRIPT)])

    def test_outside_the_window_it_holds_the_switch_and_inside_it_releases_it(self):
        for now, held in (("12:00", True), ("21:59", True), ("22:00", False), ("23:30", False),
                          ("00:00", False), ("06:59", False), ("07:00", True)):
            self.assertEqual(self.quiet("22:00-07:00", now).returncode, 0)
            self.assertEqual(self.switch.exists(), held, now)
        self.quiet("09:00-17:00", "08:00")
        self.assertEqual(self.switch.read_text(), "quiet-hours\n")
        self.quiet("09:00-17:00", "12:00")
        self.assertFalse(self.switch.exists())

    def test_a_switch_the_owner_set_is_never_removed(self):
        for content in ("", "owner\n", "quiet-hours and more\n"):
            self.switch.write_text(content)
            self.quiet("00:00-23:59", "12:00")
            self.assertEqual(self.switch.read_text(), content)
            run(["sh", str(QUIET), "--release", str(self.switch)])
            self.assertEqual(self.switch.read_text(), content)

    def test_release_drops_only_its_own_switch_and_never_follows_a_symlink(self):
        self.quiet("09:00-17:00", "08:00")
        run(["sh", str(QUIET), "--release", str(self.switch)])
        self.assertFalse(self.switch.exists())
        target = self.dir / "target"
        self.switch.symlink_to(target)
        self.quiet("09:00-17:00", "08:00")
        self.assertFalse(target.exists())
        self.assertTrue(self.switch.is_symlink())

    def test_malformed_windows_are_refused(self):
        for window in ("22-07", "24:00-07:00", "22:60-07:00", "07:00-07:00", "nonsense", "7:00-9:00"):
            result = self.quiet(window, "12:00")
            self.assertEqual(result.returncode, 2, window)
            self.assertFalse(self.switch.exists(), window)

    def test_install_writes_the_minute_check_and_unset_keeps_while_empty_turns_it_off(self):
        result = self.install("00:00-00:01")
        self.assertEqual(result.returncode, 0, result.stderr)
        cron = (self.dir / "cron-quiet").read_text()
        self.assertIn(f"* * * * * root {self.dir}/agentc-quiet-hours 00:00-00:01 {self.switch}", cron)
        self.assertEqual(self.install(None).returncode, 0)
        self.assertTrue((self.dir / "cron-quiet").exists())
        self.switch.write_text("quiet-hours\n")
        self.assertEqual(self.install("").returncode, 0)
        self.assertFalse((self.dir / "cron-quiet").exists())
        self.assertFalse(self.switch.exists())

    def test_install_fails_without_a_cron_daemon_before_touching_the_switch(self):
        result = self.install("09:00-09:01", extra="has_cron_daemon() { false; }; ")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("need a cron daemon", result.stderr)
        self.assertFalse(self.switch.exists())
        self.assertFalse((self.dir / "cron-quiet").exists())

    def test_the_cron_daemon_check_looks_on_path_for_cron_or_crond(self):
        bin_dir = self.dir / "bin"
        bin_dir.mkdir()
        check = f'source "$1"; PATH="{bin_dir}"; has_cron_daemon'
        self.assertNotEqual(run(["bash", "-c", check, "bash", str(SCRIPT)]).returncode, 0)
        for name in ("crond", "cron"):
            daemon = bin_dir / name
            daemon.write_text("#!/bin/sh\n")
            daemon.chmod(0o755)
            self.assertEqual(run(["bash", "-c", check, "bash", str(SCRIPT)]).returncode, 0, name)
            daemon.unlink()

    def test_jobs_that_need_claiming_outside_the_window_are_warned_about(self):
        code = (f'QUIET_SCRIPT="{QUIET}"; e2e_ready() {{ true; }}; has_systemd() {{ true; }}; UPDATE_TIMER=1; ')
        warned = run(["bash", "-c", f'source "$1"; {code} QUIET_HOURS=09:00-17:00; quiet_hours_conflicts', "bash", str(SCRIPT)])
        self.assertIn("end-to-end canary starts at 00:00", warned.stderr)
        self.assertIn("updater starts at 00:00", warned.stderr)
        quiet = run(["bash", "-c", f'source "$1"; {code} QUIET_HOURS=22:00-07:00; quiet_hours_conflicts', "bash", str(SCRIPT)])
        self.assertEqual(quiet.stderr, "")
        self.assertEqual(bash('calendar_start "*-*-* 07:30"').strip(), "07:30")

    def test_install_refuses_a_bad_window_before_writing_anything(self):
        self.assertNotEqual(self.install("25:00-07:00").returncode, 0)
        self.assertFalse((self.dir / "cron-quiet").exists())


CONTAINMENT = HERE / "containment-suite.sh"
HARNESS_OUTPUT = {"claude": "2.1.326 (Claude Code)", "codex": "codex-cli 0.169.0"}
HARNESS_VERSION = {"claude": "2.1.326", "codex": "0.169.0"}


class OptionalHarness(unittest.TestCase):
    """host-setup installs, pins and prepares each harness the owner has and skips the other,
    for the implementer and the reviewer alike. Runs without root: `install`, `sudo`, `chown`
    and the ownership walk are stubbed, and every path is under a temporary directory."""

    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.dir = Path(self.tmp.name)
        self.home, self.prefix, self.state, self.etc = (self.dir / n for n in ("home", "opt", "var", "etc"))
        (self.home / ".local/bin").mkdir(parents=True)
        for path in (self.prefix / "bin", self.state, self.etc):
            path.mkdir(parents=True)
        for name, text in (("agentc-supervisor", "#!/bin/sh\nprintf 'seed %s\\n' \"$*\"\n"),
                           ("agent-coordinator", "#!/bin/sh\n"), ("agentc-push", "#!/bin/sh\n")):
            self.executable(self.dir / name, text)

    def executable(self, path, text):
        path.write_text(text)
        path.chmod(0o755)

    def install_harness(self, name):
        self.executable(self.home / ".local/bin" / name,
                        f"#!/bin/sh\n[ \"$1\" = --version ] && echo '{HARNESS_OUTPUT[name]}'\n")

    def script(self, code):
        return f"""set -euo pipefail; source "$1"
OWNER=owner; OWNER_HOME={self.home}; PREFIX={self.prefix}; STATE={self.state}; LOCKS={self.state}/locks; ETC={self.etc}
E2E_ENV={self.etc}/e2e-canary.env
SUPERVISOR={self.dir}/agentc-supervisor; CLI={self.dir}/agent-coordinator; PUSH={self.dir}/agentc-push
install() {{ local a=(); while [ $# -gt 0 ]; do case $1 in -o|-g) shift 2;; *) a+=("$1"); shift;; esac; done; command install "${{a[@]}}"; }}
sudo() {{ shift 2; "$@"; }}
protected_chain() {{ :; }}
chown() {{ :; }}
id() {{ command id -u; }}
bubblewrap_setting() {{ :; }}
detect_browser() {{ echo /usr/bin/chromium; }}
{code}"""

    def sh(self, code):
        return subprocess.run(["bash", "-c", self.script(code), "bash", str(SCRIPT)],
                              capture_output=True, text=True, env={"PATH": os.environ["PATH"]})

    def setup_host(self, *, check=True):
        result = self.sh("select_harnesses; create_dirs; install_binaries; install_seeds; write_config")
        if check:
            self.assertEqual(result.returncode, 0, result.stderr)
        return result

    def pins(self):
        text = (self.etc / "supervisor.toml").read_text()
        return text.split("[pinned]\n")[1].split("\n\n")[0].splitlines()

    def role_dir(self, role, child):
        return self.state / role / child

    def only(self, present):
        absent = "codex" if present == "claude" else "claude"
        self.install_harness(present)
        result = self.setup_host()
        for line in (result.stdout + result.stderr).splitlines():
            self.assertFalse(line.startswith("refusing"), line)
        skipped = [line for line in result.stdout.splitlines() if "skipping harness" in line]
        self.assertEqual(len(skipped), 1, result.stdout)
        self.assertIn(absent, skipped[0])
        self.assertNotIn(present, skipped[0])
        self.assertEqual((self.prefix / f"bin/{present}").read_text(), (self.home / f".local/bin/{present}").read_text())
        self.assertFalse((self.prefix / f"bin/{absent}").exists())
        self.assertEqual([line for line in self.pins() if not line.startswith("#")],
                         [f'{present} = "{HARNESS_VERSION[present]}"'])
        self.assertNotIn(f"{absent} =", "\n".join(self.pins()))
        return absent

    def test_only_claude_is_installed_pinned_and_prepared_for_both_roles(self):
        self.only("claude")
        for role in ("impl", "rev"):
            self.assertTrue((self.role_dir(role, "claude-config") / "settings.json").is_file(), role)
            self.assertTrue((self.role_dir(role, "claude-config") / "CLAUDE.md").is_file(), role)
            self.assertTrue(self.role_dir(role, "home").is_dir())
            self.assertFalse(self.role_dir(role, "codex-home").exists(), role)
        # The reviewer's seed is generated for the reviewer role, the implementer's for its own.
        self.assertIn("settings --role reviewer", (self.role_dir("rev", "claude-config") / "settings.json").read_text())
        self.assertIn("settings --role implementer", (self.role_dir("impl", "claude-config") / "settings.json").read_text())

    def test_only_codex_is_installed_pinned_and_prepared_for_both_roles(self):
        self.only("codex")
        for role in ("impl", "rev"):
            self.assertTrue(self.role_dir(role, "codex-home").is_dir(), role)
            self.assertTrue(self.role_dir(role, "home").is_dir())
            self.assertFalse(self.role_dir(role, "claude-config").exists(), role)
        self.assertTrue((self.etc / "cargo-config.toml").is_file())

    def test_a_stale_copy_of_a_skipped_harness_is_removed_and_its_pin_dropped(self):
        for name in ("claude", "codex"):
            self.install_harness(name)
        self.setup_host()
        self.assertEqual(len([line for line in self.pins() if not line.startswith("#")]), 2)
        (self.home / ".local/bin/codex").unlink()
        self.setup_host()
        self.assertFalse((self.prefix / "bin/codex").exists())
        self.assertEqual([line for line in self.pins() if not line.startswith("#")], ['claude = "2.1.326"'])

    def lock_modes(self):
        locks = self.state / "locks"
        return {p.name: p.stat().st_mode & 0o777 for p in [locks, *sorted(locks.iterdir())]}

    def test_the_update_and_canary_locks_are_root_only_in_a_private_directory(self):
        self.install_harness("claude")
        self.setup_host()
        # Neither the directory nor a lock file grants group or other any access, so an
        # unprivileged user is refused on open(2) (search on the directory comes first).
        self.assertEqual(self.lock_modes(), {"locks": 0o700, "e2e-canary.lock": 0o600, "update.lock": 0o600})

    def test_an_upgrade_removes_the_old_world_readable_locks_and_repairs_the_modes(self):
        self.install_harness("claude")
        self.state.mkdir(parents=True, exist_ok=True)
        for name in ("update.lock", "e2e-canary.lock"):
            (self.state / name).write_text("")
            (self.state / name).chmod(0o644)
        (self.state / "locks").mkdir()
        (self.state / "locks").chmod(0o755)
        (self.state / "locks/update.lock").write_text("")
        (self.state / "locks/update.lock").chmod(0o644)
        self.setup_host()
        self.assertFalse((self.state / "update.lock").exists())
        self.assertFalse((self.state / "e2e-canary.lock").exists())
        self.assertEqual(self.lock_modes(), {"locks": 0o700, "e2e-canary.lock": 0o600, "update.lock": 0o600})

    def test_with_both_installed_nothing_is_skipped_and_both_are_pinned(self):
        for name in ("claude", "codex"):
            self.install_harness(name)
        result = self.setup_host()
        self.assertNotIn("skipping", result.stdout + result.stderr)
        self.assertEqual(self.pins(), ['claude = "2.1.326"', 'codex = "0.169.0"'])
        for role in ("impl", "rev"):
            self.assertTrue(self.role_dir(role, "codex-home").is_dir())
            self.assertTrue((self.role_dir(role, "claude-config") / "settings.json").is_file())

    def refused(self, code, *, installed, message):
        for name in installed:
            self.install_harness(name)
        result = self.sh(f"""changed() {{ echo "CHANGED $1"; }}
          for step in require_bubblewrap create_users create_dirs install_binaries install_seeds write_config; do
            eval "$step() {{ changed $step; }}"
          done
          require_root() {{ :; }}
          main""")
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("refusing", result.stderr)
        self.assertIn(message, result.stderr)
        # Nothing on the host changed before the refusal.
        self.assertNotIn("CHANGED", result.stdout)
        self.assertEqual(list(self.prefix.joinpath("bin").iterdir()), [])

    def test_neither_harness_installed_is_refused_before_anything_changes(self):
        self.refused("", installed=[], message="no agent harness is installed")

    def test_a_role_naming_a_missing_harness_is_refused_before_anything_changes(self):
        (self.etc / "supervisor.toml").write_text('[pinned]\nclaude = "1"\n\n# KEEP\n[run]\nharness = "codex"  # primary\n')
        self.install_harness("claude")
        self.refused("", installed=["claude"], message="names harness codex, which is not installed")
        (self.etc / "supervisor.toml").write_text('[health.fallback]\nharness = "claude"\n')
        shutil.rmtree(self.home / ".local")
        (self.home / ".local/bin").mkdir(parents=True)
        self.refused("", installed=["codex"], message="names harness claude, which is not installed")

    def test_e2e_harnesses_naming_a_missing_harness_is_refused_before_anything_changes(self):
        (self.etc / "e2e-canary.env").write_text("E2E_PROJECT=p\nE2E_HARNESSES=claude, codex\n")
        self.refused("", installed=["claude"], message="E2E_HARNESSES")

    def test_commented_and_other_harness_settings_do_not_count_as_naming_a_harness(self):
        (self.etc / "supervisor.toml").write_text('# harness = "codex"\n[run]\nharness = "claude"\n')
        self.install_harness("claude")
        result = self.setup_host()
        self.assertEqual(result.returncode, 0)

    def test_the_canary_defaults_to_the_installed_harness(self):
        self.install_harness("codex")
        out = self.sh("select_harnesses >/dev/null; e2e_harnesses; e2e_env_file | grep '^# E2E_HARNESSES='")
        self.assertEqual(out.stdout.splitlines(), ["codex", "# E2E_HARNESSES=codex"], out.stderr)
        self.install_harness("claude")
        out = self.sh("select_harnesses >/dev/null; e2e_harnesses")
        self.assertEqual(out.stdout.split(), ["claude"])

    def test_next_steps_name_only_the_installed_harness(self):
        self.install_harness("claude")
        out = self.sh("select_harnesses >/dev/null; harness_steps; push_steps").stdout
        self.assertIn("claude setup-token", out)
        self.assertNotIn("codex login", out)
        self.assertIn("--harness claude", out)
        self.install_harness("codex")
        (self.home / ".local/bin/claude").unlink()
        out = self.sh("select_harnesses >/dev/null; harness_steps; push_steps").stdout
        self.assertIn("codex login", out)
        self.assertNotIn("setup-token", out)
        self.assertIn('[run] harness = "codex"', out)
        self.assertIn("--harness codex", out)


class OptionalHarnessInTheSuite(unittest.TestCase):
    """containment-suite.sh skips the checks of a harness that is neither installed nor pinned,
    and fails one that is pinned but missing or reports another version."""

    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.dir = Path(self.tmp.name)
        (self.dir / "bin").mkdir()

    def suite(self, code, pins=(), installed=()):
        config = self.dir / "supervisor.toml"
        config.write_text("[pinned]\n" + "".join(f'{n} = "{v}"\n' for n, v in pins)
                          + "\n[push_helper]\nclaude = \"not-a-pin\"\n")
        for name, version in installed:
            path = self.dir / "bin" / name
            path.write_text(f"#!/bin/sh\necho 'tool {version}'\n")
            path.chmod(0o755)
        script = f"""set -uo pipefail; source "$1"
PREFIX={self.dir}; CONFIG={config}
as() {{ shift; "$@"; }}
{code}"""
        return subprocess.run(["bash", "-c", script, "bash", str(CONTAINMENT)], capture_output=True, text=True)

    def test_an_unpinned_missing_harness_is_skipped_for_both_roles(self):
        out = self.suite("""select_harnesses; echo "absent=${ABSENT_HARNESSES[*]}"
          for user in agentc-impl agentc-rev; do
            harness_skipped codex "$user/codex: sandbox checks" && echo "skipped $user"
            harness_skipped claude "$user/claude: sandbox checks" || echo "run $user"
          done""", pins=[("claude", "2.1.326")], installed=[("claude", "2.1.326")])
        self.assertEqual(out.returncode, 0, out.stderr)
        lines = out.stdout.splitlines()
        self.assertEqual([line for line in lines if line.startswith("FAIL")], [])
        self.assertIn("absent=codex", lines)
        for user in ("agentc-impl", "agentc-rev"):
            self.assertIn(f"SKIP {user}/codex: sandbox checks (codex is not installed and not pinned on this host)", lines)
            self.assertIn(f"run {user}", lines)

    def test_the_swapped_host_skips_claude(self):
        out = self.suite("select_harnesses; echo \"absent=${ABSENT_HARNESSES[*]}\"; harness_skipped claude 'x'",
                         pins=[("codex", "0.169.0")], installed=[("codex", "0.169.0")])
        self.assertIn("absent=claude", out.stdout)
        self.assertIn("SKIP x (claude is not installed and not pinned on this host)", out.stdout)
        self.assertNotIn("FAIL", out.stdout)

    def test_the_profile_checks_skip_the_absent_harness_for_the_reviewer_too(self):
        out = self.suite("""select_harnesses
          expect_ok() { echo "RAN $1"; }
          role_of() { echo reviewer; }
          codex_reviewer_refused() { echo "RAN refusal"; }
          check_profiles agentc-rev""", pins=[("claude", "2.1.326")], installed=[("claude", "2.1.326")])
        self.assertEqual(out.returncode, 0, out.stderr)
        self.assertIn("SKIP agentc-rev/codex: preflight (codex is not installed and not pinned on this host)", out.stdout)
        self.assertIn("SKIP agentc-rev/codex: project_doc_max_bytes=0", out.stdout)
        self.assertIn("RAN agentc-rev/claude: preflight clean", out.stdout)
        self.assertIn("RAN agentc-rev/claude: --safe-mode", out.stdout)
        self.assertNotIn("RAN refusal", out.stdout)

    def test_a_pinned_harness_with_no_binary_fails(self):
        out = self.suite("select_harnesses; echo \"absent=${ABSENT_HARNESSES[*]}\"",
                         pins=[("claude", "2.1.326"), ("codex", "0.169.0")], installed=[("claude", "2.1.326")])
        self.assertIn("FAIL codex: pinned 0.169.0 but", out.stdout)
        self.assertIn("absent=\n", out.stdout)

    def test_a_harness_reporting_another_version_fails(self):
        out = self.suite("select_harnesses", pins=[("claude", "2.1.326")], installed=[("claude", "2.1.999")])
        self.assertIn("FAIL claude:", out.stdout)
        self.assertIn("does not report pinned version 2.1.326", out.stdout)

    def test_an_installed_unpinned_binary_fails_and_a_matching_one_is_silent(self):
        out = self.suite("select_harnesses", installed=[("codex", "0.169.0")])
        self.assertIn("FAIL codex:", out.stdout)
        ok = self.suite("select_harnesses", pins=[("claude", "2.1.326"), ("codex", "0.169.0")],
                        installed=[("claude", "2.1.326"), ("codex", "0.169.0")])
        self.assertEqual(ok.stdout, "")
        self.assertEqual(ok.returncode, 0)

    def test_the_pin_is_read_only_from_the_pinned_table(self):
        out = self.suite("pinned_version claude; pinned_version codex", pins=[("codex", "0.169.0")])
        self.assertEqual(out.stdout.split(), ["0.169.0"])

    def test_check_seeds_runs_under_set_u_with_real_bash(self):
        """`local base=... seeds=("$base")` reads base before bash assigns it, so under `set -u`
        the suite died after its first checks. Every command is stubbed; the descriptions and
        arguments that reach expect_fail/expect_ok show which seeds were probed."""
        for installed, probed in (([("claude", "2.1.326")], ["/var/lib/agentc/impl", "/var/lib/agentc/impl/claude-config", "/etc/agentc"]),
                                  ([], ["/var/lib/agentc/impl", "/etc/agentc"])):
            with self.subTest(claude=bool(installed)):
                out = self.suite("""set -u
                  expect_fail() { echo "FAILCHECK $1"; }
                  expect_ok() { echo "OKCHECK $1"; }
                  check_seeds agentc-impl; echo "done rc=$?" """, pins=installed, installed=installed)
                self.assertEqual(out.returncode, 0, out.stderr)
                self.assertNotIn("unbound variable", out.stderr)
                self.assertIn("done rc=0", out.stdout)
                for path in probed:
                    self.assertIn(f"FAILCHECK agentc-impl: cannot create entries in protected {path}", out.stdout)
                self.assertIn("OKCHECK agentc-impl: per-launch Cargo baseline is seeded", out.stdout)

    def test_every_harness_specific_check_is_gated_in_main(self):
        main = subprocess.run(["bash", "-c", 'source "$1"; declare -f main', "bash", str(CONTAINMENT)],
                              capture_output=True, text=True).stdout
        for gated in ("check_codex_sandbox", "check_claude_sandbox", "check_claude_launch", "check_claude_token",
                      "check_relay_probe", "check_candidate_token", "check_reviewer_claude_nesting",
                      "check_push_kill", "check_push_launch", "install_dummy_tokens"):
            lines = main.splitlines()
            at = next(i for i, line in enumerate(lines) if gated in line)
            self.assertTrue(any("harness_skipped" in line or "harness_absent" in line for line in lines[max(0, at - 4):at + 1]),
                            gated)


if __name__ == "__main__":
    unittest.main()
