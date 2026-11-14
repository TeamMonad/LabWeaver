"""No play may inherit `connection: local` into tasks delegated to other hosts.

A play-level `connection: local` also applies to `delegate_to: <worker>` tasks unless
the worker's inventory entry sets its own connection, so those tasks silently run on
the controller (observed: the attached-network canary stat'ed .63's /etc/cni/net.d).
"""

from pathlib import Path
import unittest

import yaml

PLAYBOOKS = Path(__file__).resolve().parents[2] / "deploy/ansible/playbooks"
LOCAL = {"localhost", "127.0.0.1", "{{ 'localhost' }}"}


def tasks(items):
    for task in items or []:
        yield task
        for key in ("block", "rescue", "always"):
            yield from tasks(task.get(key))


class DelegatedConnectionTests(unittest.TestCase):
    def test_no_worker_delegation_inherits_local_connection(self):
        offenders = []
        for path in sorted(PLAYBOOKS.glob("*.yml")):
            for play in yaml.safe_load(path.read_text()) or []:
                if not isinstance(play, dict) or play.get("connection") != "local":
                    continue
                for section in ("pre_tasks", "tasks", "post_tasks", "handlers"):
                    for task in tasks(play.get(section)):
                        target = task.get("delegate_to")
                        if target is not None and str(target) not in LOCAL:
                            offenders.append(path.name + ": " + task.get("name", "?"))
        self.assertEqual(offenders, [])

    def test_attached_network_play_has_no_connection_local(self):
        play = yaml.safe_load((PLAYBOOKS / "v3-attached-networks.yml").read_text())[0]
        self.assertNotIn("connection", play)


if __name__ == "__main__":
    unittest.main()
