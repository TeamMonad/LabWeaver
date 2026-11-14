"""restart-agent settle wait: a transient non-OK may pass, a persistent non-OK must fail."""

import importlib.util
from pathlib import Path
import unittest
from unittest import mock

ROOT = Path(__file__).resolve().parents[2]
SPEC = importlib.util.spec_from_file_location("netcheck", ROOT / "deploy/ansible/files/v3-network-check.py")
NETCHECK = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(NETCHECK)

OLD = {"metadata": {"name": "cilium-old", "uid": "old"}, "spec": {"nodeName": "v1-worker-158"}, "status": {}}
NEW = {"metadata": {"name": "cilium-new", "uid": "new"}, "spec": {"nodeName": "v1-worker-158"},
       "status": {"conditions": [{"type": "Ready", "status": "True"}]}}


class Clock:
    def __init__(self):
        self.now = 0.0

    def monotonic(self):
        return self.now

    def sleep(self, seconds):
        self.now += seconds


class RestartAgentSettleTests(unittest.TestCase):
    def run_restart(self, agents):
        clock = Clock()
        pods = iter([{"items": [OLD]}] + [{"items": [NEW]}] * 1000)
        with mock.patch.object(NETCHECK, "get", lambda *a: next(pods)), \
                mock.patch.object(NETCHECK, "delete_uid", lambda *a: None), \
                mock.patch.object(NETCHECK, "agents", agents), \
                mock.patch.object(NETCHECK.time, "monotonic", clock.monotonic), \
                mock.patch.object(NETCHECK.time, "sleep", clock.sleep):
            return NETCHECK.restart_agent("v1-worker-158"), clock.now

    def test_transient_non_ok_settles_to_pass(self):
        calls = []

        def agents():
            calls.append(1)
            if len(calls) < 4:
                raise RuntimeError("Cilium agents not all OK: DoFunc is nil")
            return {"v1-worker-158": {"status": "OK"}}
        result, elapsed = self.run_restart(agents)
        self.assertEqual(result["newUid"], "new")
        self.assertLess(elapsed, 300)

    def test_persistent_non_ok_fails_at_deadline(self):
        def agents():
            raise RuntimeError("Cilium agents not all OK: still failing")
        with self.assertRaisesRegex(RuntimeError, "still failing"):
            self.run_restart(agents)


if __name__ == "__main__":
    unittest.main()
