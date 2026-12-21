#!/usr/bin/env python3
import json
import os
import pathlib
import subprocess
import sys
import tempfile
import unittest

REPO = pathlib.Path(__file__).resolve().parent.parent
SCRIPT = REPO / "scripts" / "verify-memory-value.py"

BIN = os.environ.get("NORMA_BIN", str(REPO / "target" / "release" / "norma"))


def run_script(args, env=None, timeout=300):
    run_env = os.environ.copy()
    if env:
        run_env.update(env)
    return subprocess.run(
        [sys.executable, str(SCRIPT), *args],
        cwd=REPO,
        env=run_env,
        stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        timeout=timeout,
    )


class VerifyMemoryValueTest(unittest.TestCase):
    def test_bad_binary_rejected_without_raw_output(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            missing = root / "missing"
            proc = run_script(["--bin", str(missing), "--json"], timeout=30)
            self.assertNotEqual(proc.returncode, 0)
            payload = json.loads(proc.stdout)
            self.assertFalse(payload["ok"])
            self.assertEqual(payload["error"], "binary_missing")
            self.assertNotIn("Traceback", proc.stdout + proc.stderr)

            bogus = root / "bogus-binary"
            bogus.write_text("#!/bin/sh\necho not-a-version\n")
            bogus.chmod(0o700)
            proc = run_script(["--bin", str(bogus), "--json"], timeout=30)
            self.assertNotEqual(proc.returncode, 0)
            payload = json.loads(proc.stdout)
            self.assertFalse(payload["ok"])
            self.assertEqual(payload["error"], "binary_version_invalid")

            bogus.write_text("#!/bin/sh\necho 'norma 0.4.1 unexpected-extra-data'\n")
            proc = run_script(["--bin", str(bogus), "--json"], timeout=30)
            self.assertEqual(json.loads(proc.stdout)["error"], "binary_version_invalid")
            self.assertNotIn("unexpected-extra-data", proc.stdout + proc.stderr)

            marker = root / "env-dump"
            bad = root / "bad-binary"
            bad.write_text(
                "#!/bin/sh\n"
                f"env > '{marker}'\n"
                "echo RAW_STDOUT_CANARY\n"
                "echo RAW_STDERR_CANARY >&2\n"
                "exit 1\n"
            )
            bad.chmod(0o700)
            canary = "env-canary-" + str(os.getpid())
            proc = run_script(
                ["--bin", str(bad), "--json"],
                env={"OPENAI_API_KEY": canary, "NORMA_DATA_DIR": "/tmp/not-inherited"},
                timeout=30,
            )
            self.assertNotEqual(proc.returncode, 0)
            payload = json.loads(proc.stdout)
            self.assertFalse(payload["ok"])
            self.assertEqual(payload["error"], "binary_version_failed")
            combined = proc.stdout + proc.stderr
            for token in ("RAW_STDOUT_CANARY", "RAW_STDERR_CANARY", "Traceback", canary):
                self.assertNotIn(token, combined)
            dumped = marker.read_text()
            self.assertNotIn("OPENAI_API_KEY", dumped)
            self.assertNotIn("NORMA_DATA_DIR", dumped)
            self.assertNotIn(canary, dumped)

    def test_two_runs_stable_core_results(self):
        self.assertTrue(os.path.isfile(BIN), f"missing binary: {BIN}")
        runs = []
        for _ in range(2):
            proc = run_script(["--bin", BIN, "--json"], timeout=300)
            self.assertEqual(proc.returncode, 0, proc.stdout + proc.stderr)
            self.assertNotIn("Traceback", proc.stdout + proc.stderr)
            payload = json.loads(proc.stdout)
            self.assertTrue(payload["ok"])
            self.assertTrue(payload["hard"]["passed"])
            self.assertEqual(payload["exploratory"]["denominator"], 12)
            self.assertEqual(payload["exploratory"]["distractors"], 108)
            self.assertIn("not a QA accuracy rate", payload["exploratory"]["note"])
            self.assertEqual(payload["versions"]["modes"]["cli_explicit_supersede"]["latest_only"], 12)
            self.assertEqual(payload["versions"]["status"]["plain"]["contested"], 72)
            self.assertEqual(payload["versions"]["modes"]["cli_uncaused_duplicates"]["arbitration_hints"], 12)
            self.assertEqual(payload["versions"]["unrelated_conflicts"], 0)
            self.assertEqual(payload["exploratory"]["retrieval"]["exact"]["cli"]["hits"], 12)
            runs.append((payload["hard"], payload["versions"]))
        self.assertEqual(runs[0], runs[1])


if __name__ == "__main__":
    unittest.main()
