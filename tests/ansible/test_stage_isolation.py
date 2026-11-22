"""Render the stage isolation template exactly as cluster-bootstrap.py does."""

from pathlib import Path
import unittest

import yaml
from jinja2 import Environment, StrictUndefined

ROOT = Path(__file__).resolve().parents[2]
TEMPLATE = ROOT / "deploy/ansible/templates/v3-stage-isolation.yaml.j2"
CONTROLLERS = ["system:serviceaccount:kubevirt:kubevirt-controller", "system:serviceaccount:cdi:cdi-sa"]


def render(stage, node_admin):
    text = Environment(undefined=StrictUndefined).from_string(TEMPLATE.read_text()).render(
        stage=stage, node_admin=node_admin, project_pod_controllers=CONTROLLERS)
    return {(o["kind"], o["metadata"]["name"]): o for o in yaml.safe_load_all(text) if o}


class StageIsolationTemplateTests(unittest.TestCase):
    def test_renders_valid_yaml_for_every_stage(self):
        for stage in ("dev", "test", "prod"):
            for node_admin in (True, False):
                with self.subTest(stage=stage, node_admin=node_admin):
                    objects = render(stage, node_admin)
                    self.assertIn(("ValidatingAdmissionPolicy", "lw-" + stage + "-project-pods"), objects)
                    self.assertIn(("ClusterRoleBinding", "lw-" + stage + "-node-reader"), objects)
                    self.assertEqual(("ClusterRoleBinding", "lw-" + stage + "-node-admin") in objects, node_admin)

    def test_project_pods_exempts_exactly_the_observed_controllers(self):
        policy = render("dev", True)[("ValidatingAdmissionPolicy", "lw-dev-project-pods")]
        condition = policy["spec"]["matchConditions"][0]["expression"]
        self.assertEqual(condition, "!(request.userInfo.username in ['" + "', '".join(CONTROLLERS) + "'])")

    def test_cluster_wide_pod_reads_only_via_node_admin(self):
        objects = render("dev", True)
        self.assertEqual(objects[("ClusterRole", "lw-node-reader")]["rules"], [{"apiGroups": [""], "resources": ["nodes"], "verbs": ["get", "list", "watch"]}])
        self.assertIn({"apiGroups": [""], "resources": ["pods"], "verbs": ["list", "watch"]}, objects[("ClusterRole", "lw-node-admin")]["rules"])

    def test_project_role_and_runtimeclass_grants(self):
        objects = render("dev", True)
        rules = objects[("ClusterRole", "lw-resource-project")]["rules"]
        verbs = ["get", "list", "watch", "create", "update", "patch", "delete"]
        core = next(r for r in rules if r["apiGroups"] == [""] and "pods" in r["resources"])
        self.assertTrue({"secrets", "configmaps"} <= set(core["resources"]))
        self.assertEqual(core["verbs"], verbs)
        cdi = next(r for r in rules if "cdi.kubevirt.io" in r["apiGroups"])
        self.assertIn("datasources", cdi["resources"])
        self.assertEqual(cdi["verbs"], verbs)
        runtime = objects[("ClusterRole", "lw-dev-worker-bootstrap")]["rules"][0]
        self.assertEqual(set(runtime["resourceNames"]), {"labweaver-sandbox", "labweaver-user", "labweaver-privileged", "labweaver-task"})


    def test_attached_network_grants(self):
        objects = render("dev", True)
        verbs = ["get", "list", "watch", "create", "update", "patch", "delete"]
        worker = objects[("ClusterRole", "lw-dev-worker-bootstrap")]["rules"]
        ovn = next(r for r in worker if r["apiGroups"] == ["kubeovn.io"])
        self.assertEqual(set(ovn["resources"]), {"vpcs", "subnets", "ips"})
        self.assertEqual(ovn["verbs"], verbs)
        project = objects[("ClusterRole", "lw-resource-project")]["rules"]
        nad = next(r for r in project if "k8s.cni.cncf.io" in r["apiGroups"])
        self.assertIn("network-attachment-definitions", nad["resources"])
        self.assertEqual(nad["verbs"], verbs)
        boundary = objects[("ValidatingAdmissionPolicy", "lw-dev-worker-boundary")]["spec"]["matchConstraints"]["resourceRules"]
        fence = next(r for r in boundary if r["apiGroups"] == ["kubeovn.io"])
        self.assertEqual(set(fence["resources"]), {"vpcs", "subnets", "ips"})
        rule = objects[("ValidatingAdmissionPolicy", "lw-dev-worker-boundary")]["spec"]["validations"][0]["expression"]
        # Kube-OVN keeps stopped VMs' addresses; only those of dev subnets/project namespaces may be deleted.
        self.assertIn("request.resource.resource == 'ips' && request.operation == 'DELETE'", rule)
        self.assertIn("oldObject.spec.podType == 'VirtualMachine'", rule)
        self.assertIn("oldObject.spec.subnet.startsWith('lw-dev-net-')", rule)
        self.assertIn("oldObject.spec.namespace.matches('^lw-dev-p-[0-9a-f]{32}$')", rule)

    def test_vm_console_tunnel_and_clone_grants(self):
        rules = render("dev", True)[("ClusterRole", "lw-resource-project")]["rules"]
        sub = next(r for r in rules if r["apiGroups"] == ["subresources.kubevirt.io"])
        self.assertEqual(set(sub["resources"]), {"virtualmachineinstances/vnc", "virtualmachineinstances/console", "virtualmachineinstances/portforward"})
        self.assertEqual(sub["verbs"], ["get"])
        clone = next(r for r in rules if r.get("resources") == ["datavolumes/source"])
        self.assertEqual((clone["apiGroups"], clone["verbs"]), (["cdi.kubevirt.io"], ["create"]))
        self.assertFalse(any(res.startswith("virtualmachines/") for r in rules for res in r["resources"]))

if __name__ == "__main__":
    unittest.main()
