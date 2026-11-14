"""Attached-network helper range facts and the two-phase playbook shape."""

import importlib.util
from pathlib import Path
import unittest

import yaml

ROOT = Path(__file__).resolve().parents[2]
SPEC = importlib.util.spec_from_file_location("attached", ROOT / "deploy/ansible/files/v3-attached-networks.py")
ATTACHED = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(ATTACHED)
PLAYBOOK = ROOT / "deploy/ansible/playbooks/v3-attached-networks.yml"
GOOD = {"defaultCidr": "172.25.0.0/16", "joinCidr": "172.26.0.0/16", "serviceCidr": "10.96.0.0/12"}


class RangeFactTests(unittest.TestCase):
    def test_approved_ranges_render_explicit_chart_values(self):
        self.assertEqual(ATTACHED.ranges(GOOD, "10.96.0.0/12"), {
            "ipv4.POD_CIDR": "172.25.0.0/16", "ipv4.POD_GATEWAY": "172.25.0.1",
            "ipv4.JOIN_CIDR": "172.26.0.0/16", "ipv4.SVC_CIDR": "10.96.0.0/12"})

    def test_reserved_ranges_are_rejected(self):
        for key, value in (("defaultCidr", "10.16.0.0/16"), ("joinCidr", "100.64.0.0/16"), ("defaultCidr", "172.16.0.0/20"),
                           ("joinCidr", "172.17.0.0/16"), ("defaultCidr", "172.24.128.0/17"), ("joinCidr", "172.25.0.0/24")):
            with self.subTest(key=key, value=value), self.assertRaises(RuntimeError):
                ATTACHED.ranges({**GOOD, key: value}, "10.96.0.0/12")

    def test_service_range_must_match_the_live_apiserver(self):
        with self.assertRaises(RuntimeError):
            ATTACHED.ranges(GOOD, "10.112.0.0/12")


class PlaybookShapeTests(unittest.TestCase):
    def setUp(self):
        self.play = yaml.safe_load(PLAYBOOK.read_text())[0]
        self.tasks = {t["name"]: t for t in self.play["tasks"]}

    def test_phase_and_protected_inputs_are_required(self):
        conditions = " ".join(self.tasks["Require protected explicit inputs and a known phase"]["ansible.builtin.assert"]["that"])
        self.assertIn("attached_network_phase in ['canary', 'expand']", conditions)
        self.assertIn("attached_network_baseline", conditions)
        self.assertIn("attached_network_ranges", conditions)

    def test_cilium_must_not_be_exclusive(self):
        check = self.tasks["Require Cilium to leave other CNI configuration files in place"]
        self.assertIn("jsonpath={.data.cni-exclusive}", check["ansible.builtin.command"]["argv"])
        self.assertEqual(check["failed_when"], "cilium_exclusive.stdout != 'false'")

    def test_phase_block_checks_independently_and_rolls_back(self):
        block = self.tasks["Install this phase, then check it independently"]
        names = [t["name"] for t in block["block"]]
        for required in ("Reject primary CNI file modification", "Pre-existing Pods kept their IPs and restart counts",
                         "Cross-worker pod, ClusterIP and DNS connectivity with Cilium-managed IPs",
                         "Replace this node's Cilium agent", "Added CNI files survive a Cilium agent restart"):
            self.assertIn(required, names)
        rescue = [t["ansible.builtin.command"]["argv"][2] for t in block["rescue"] if "ansible.builtin.command" in t]
        self.assertEqual(rescue, ["rollback"])
        self.assertEqual(block["block"][0]["ansible.builtin.command"]["argv"][2], "{{ phase }}")


class RollbackOrderTests(unittest.TestCase):
    def test_crd_instances_first_then_objects_newest_first_then_crds(self):
        def obj(kind, name):
            return {"kind": kind, "metadata": {"name": name, "uid": name}}
        created = [obj("CustomResourceDefinition", "nad"), obj("DaemonSet", "kube-multus-ds"),
                   obj("CustomResourceDefinition", "subnets"), obj("CustomResourceDefinition", "vpcs"),
                   obj("Deployment", "kube-ovn-controller"), obj("DaemonSet", "kube-ovn-cni")]
        plan = [(step, o["metadata"]["name"]) for step, o in ATTACHED.rollback_plan(created)]
        self.assertEqual(plan, [
            ("instances", "nad"), ("instances", "subnets"), ("instances", "vpcs"),
            ("object", "kube-ovn-cni"), ("object", "kube-ovn-controller"), ("object", "kube-multus-ds"),
            ("object", "vpcs"), ("object", "subnets"), ("object", "nad")])
        # The controller is deleted only after every CR instance it finalizes.
        controller = plan.index(("object", "kube-ovn-controller"))
        self.assertTrue(all(i < controller for i, (step, _) in enumerate(plan) if step == "instances"))


class ExpandOrderTests(unittest.TestCase):
    def test_all_daemonsets_patched_before_any_rollout_wait(self):
        created = [{"kind": k, "metadata": {"name": n, "uid": n}} for k, n in (
            ("DaemonSet", "kube-multus-ds"), ("Deployment", "ovn-central"), ("DaemonSet", "kube-ovn-cni"),
            ("DaemonSet", "ovs-ovn"))]
        plan = [(step, o["metadata"]["name"]) for step, o in ATTACHED.expand_plan(created)]
        self.assertEqual(plan, [("patch", "kube-multus-ds"), ("patch", "kube-ovn-cni"), ("patch", "ovs-ovn"),
                                ("wait", "kube-multus-ds"), ("wait", "kube-ovn-cni"), ("wait", "ovs-ovn")])


if __name__ == "__main__":
    unittest.main()
