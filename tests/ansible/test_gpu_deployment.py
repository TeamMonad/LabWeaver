"""Rendered checks for the opt-in GPU deployment roles."""

import json
from pathlib import Path
import unittest

import yaml
from jinja2 import Environment, FileSystemLoader, StrictUndefined

try:
    from ansible.parsing.dataloader import DataLoader
    from ansible.template import Templar
except (ImportError, ModuleNotFoundError):
    DataLoader = None
    Templar = None


INSTALLATION = "00000000-0000-4000-8000-000000000001"


ROOT = Path(__file__).resolve().parents[2]


def load_yaml(path: Path):
    return yaml.safe_load(path.read_text(encoding="utf-8"))


def task_named(tasks, name):
    return next(task for task in tasks if task.get("name") == name)


def render_file(path: Path, **values):
    environment = Environment(
        loader=FileSystemLoader(str(path.parent)),
        undefined=StrictUndefined,
    )
    environment.filters['quote'] = json.dumps
    return environment.get_template(path.name).render(**values)


def render_definition(definition, **values):
    if Templar is None or DataLoader is None:
        raise unittest.SkipTest("ansible-core is required for definition rendering")
    templar = Templar(loader=DataLoader(), variables=values)

    def render(value):
        if isinstance(value, dict):
            return {key: render(item) for key, item in value.items()}
        if isinstance(value, list):
            return [render(item) for item in value]
        if not isinstance(value, str):
            return value
        return templar.template(value, fail_on_undefined=True)

    return render(definition)


def render_ansible_value(value, **values):
    """Render a scalar through Ansible's own native templating path."""

    if Templar is None or DataLoader is None:
        raise unittest.SkipTest("ansible-core is required for definition rendering")
    return Templar(loader=DataLoader(), variables=values).template(
        value,
        fail_on_undefined=True,
    )


class GpuDeploymentTests(unittest.TestCase):
    @staticmethod
    def _role_values():
        defaults = load_yaml(ROOT / "deploy/ansible/roles/gpu_device_plugin/defaults/main.yml")
        values = {key: value for key, value in defaults.items() if key != "gpu_device_plugin_image"}
        values["gpu_device_plugin_image"] = (
            load_yaml(ROOT / "deploy/versions.lock.yml")["platform_foundation"]["nvidia_device_plugin"]
        )
        return defaults, values

    def test_single_daemonset_with_config_manager_init_and_sidecar(self) -> None:
        defaults, values = self._role_values()
        daemonset = yaml.safe_load(render_file(
            ROOT / "deploy/ansible/roles/gpu_device_plugin/templates/device-plugin-daemonset.yml.j2", **values))
        self.assertEqual(daemonset["metadata"]["name"], "nvidia-device-plugin")
        self.assertEqual(daemonset["metadata"]["namespace"], "kube-system")
        pod = daemonset["spec"]["template"]["spec"]
        self.assertEqual(pod["nodeSelector"], {"labweaver.io/gpu-node": "true"})
        self.assertTrue(pod["shareProcessNamespace"])
        self.assertEqual(pod["runtimeClassName"], "nvidia")
        self.assertEqual(pod["serviceAccountName"], "nvidia-device-plugin")
        self.assertRegex(values["gpu_device_plugin_image"],
                         r"^nvcr\.io/nvidia/k8s-device-plugin:v0\.17\.0@sha256:[0-9a-f]{64}$")

        def env(container):
            return {item["name"]: item.get("value") for item in container["env"] if "value" in item}
        init = {c["name"]: c for c in pod["initContainers"]}
        main = {c["name"]: c for c in pod["containers"]}
        self.assertEqual(set(init), {"config-manager-init"})
        self.assertEqual(set(main), {"config-manager", "nvidia-device-plugin"})
        common = {"NODE_LABEL": "nvidia.com/device-plugin.config", "CONFIG_FILE_SRCDIR": "/available-configs",
                  "CONFIG_FILE_DST": "/config/config.yaml", "DEFAULT_CONFIG": "exclusive"}
        self.assertLessEqual(common.items(), env(init["config-manager-init"]).items())
        self.assertEqual(env(init["config-manager-init"])["ONESHOT"], "true")
        sidecar = env(main["config-manager"])
        self.assertLessEqual(common.items(), sidecar.items())
        self.assertEqual((sidecar["ONESHOT"], sidecar["SEND_SIGNAL"], sidecar["SIGNAL"], sidecar["PROCESS_TO_SIGNAL"]),
                         ("false", "true", "1", "nvidia-device-plugin"))
        plugin = main["nvidia-device-plugin"]
        self.assertIn("--device-list-strategy=cdi-annotations", plugin["args"])
        self.assertIn("--device-discovery-strategy=nvml", plugin["args"])
        self.assertIn("--config-file=/config/config.yaml", plugin["args"])
        for container in [*pod["initContainers"], *pod["containers"]]:
            self.assertEqual(container["image"], values["gpu_device_plugin_image"])
            self.assertNotIn("privileged", container["securityContext"])
            self.assertEqual(container["securityContext"]["capabilities"]["drop"], ["ALL"])
        mounts = {m["name"]: m for m in plugin["volumeMounts"]}
        volumes = {v["name"]: v for v in pod["volumes"]}
        self.assertTrue(mounts["dev"]["readOnly"])
        self.assertTrue(mounts["driver-root"]["readOnly"])
        self.assertEqual(volumes["driver-root"]["hostPath"]["path"], "/")
        self.assertEqual(volumes["available-configs"]["configMap"]["name"], "nvidia-device-plugin-configs")
        self.assertEqual(volumes["config"]["emptyDir"], {})
        # config-manager links /config/config.yaml into /available-configs; the plugin must see both.
        self.assertEqual(mounts["available-configs"]["mountPath"], "/available-configs")
        self.assertEqual(mounts["config"]["mountPath"], "/config")
        self.assertEqual(mounts["termination-log"]["mountPath"], "/var/lib/nvidia-device-plugin")
        self.assertEqual(plugin["terminationMessagePath"], defaults["gpu_device_plugin_termination_message_path"])
        self.assertNotIn("gpu-mode", json.dumps(daemonset))

    def test_configmap_has_exactly_exclusive_and_time_slice_modes(self) -> None:
        _, values = self._role_values()
        configmap = yaml.safe_load(render_file(
            ROOT / "deploy/ansible/roles/gpu_device_plugin/templates/device-plugin-configs.yml.j2", **values))
        self.assertEqual(configmap["metadata"]["name"], "nvidia-device-plugin-configs")
        self.assertEqual(set(configmap["data"]),
                         {"exclusive", *(f"time-slice-{n}" for n in (2, 4, 8, 10, 16))})
        self.assertEqual(yaml.safe_load(configmap["data"]["exclusive"]), {"version": "v1"})
        for replicas in (2, 4, 8, 10, 16):
            config = yaml.safe_load(configmap["data"][f"time-slice-{replicas}"])
            sharing = config["sharing"]["timeSlicing"]
            self.assertEqual(config["version"], "v1")
            self.assertTrue(sharing["renameByDefault"])
            self.assertTrue(sharing["failRequestsGreaterThanOne"])
            self.assertEqual(sharing["resources"], [{"name": "nvidia.com/gpu", "replicas": replicas}])

    def test_config_label_is_set_only_when_missing(self) -> None:
        _, values = self._role_values()
        tasks = load_yaml(ROOT / "deploy/ansible/roles/gpu_device_plugin/tasks/main.yml")
        task = task_named(tasks, "Set the device-plugin config label only where it is missing")
        self.assertEqual(task["when"], "gpu_device_plugin_config_label not in item.metadata.labels")
        node = {"metadata": {"name": "gpu-worker", "uid": "node-uid", "resourceVersion": "17", "labels": {}}}
        patch = render_definition(task["kubernetes.core.k8s_json_patch"]["patch"], item=node, **values)
        self.assertEqual(patch[0], {"op": "test", "path": "/metadata/uid", "value": "node-uid"})
        self.assertEqual(patch[1], {"op": "test", "path": "/metadata/resourceVersion", "value": "17"})
        self.assertEqual(patch[2], {"op": "add", "path": "/metadata/labels/nvidia.com~1device-plugin.config",
                                    "value": "exclusive"})
        # The role never writes labweaver.io/gpu-node; v3-user-runtime owns it.
        self.assertNotIn("labweaver.io~1gpu-node", json.dumps(tasks))

    def test_retired_objects_and_labels_are_removed_by_observed_identity(self) -> None:
        _, values = self._role_values()
        tasks = load_yaml(ROOT / "deploy/ansible/roles/gpu_device_plugin/tasks/main.yml")
        names = {(o["kind"], o["name"]) for o in values["gpu_device_plugin_legacy_objects"]}
        self.assertLessEqual({("DaemonSet", "nvidia-gpu-device-plugin-exclusive"),
                              ("DaemonSet", "nvidia-gpu-device-plugin-shared"),
                              ("ConfigMap", "nvidia-gpu-device-plugin-exclusive-config"),
                              ("ConfigMap", "nvidia-gpu-device-plugin-shared-config")}, names)
        delete = task_named(tasks, "Delete retired plugin objects by observed UID")
        self.assertEqual(delete["kubernetes.core.k8s"]["state"], "absent")
        self.assertEqual(delete["kubernetes.core.k8s"]["delete_options"]["preconditions"]["uid"],
                         "{{ item.resources[0].metadata.uid }}")
        order = [task["name"] for task in tasks]
        self.assertLess(order.index("Wait for the plugin rollout"), order.index("Delete retired plugin objects by observed UID"))
        cleanup = task_named(tasks, "Remove retired GPU-mode labels and ownership annotation")
        node = {"metadata": {"name": "gpu-worker", "uid": "node-uid", "resourceVersion": "9",
                             "labels": {"labweaver.io/gpu-mode": "exclusive", "labweaver.io/gpu-plugin-managed": "true",
                                        "unrelated": "kept"},
                             "annotations": {"labweaver.io/gpu-plugin-installation-id": "old"}}}
        patch = render_ansible_value(cleanup["kubernetes.core.k8s_json_patch"]["patch"], item=node, **values)
        self.assertEqual(patch[:2], [{"op": "test", "path": "/metadata/uid", "value": "node-uid"},
                                     {"op": "test", "path": "/metadata/resourceVersion", "value": "9"}])
        self.assertEqual(patch[2:], [
            {"op": "remove", "path": "/metadata/labels/labweaver.io~1gpu-mode"},
            {"op": "remove", "path": "/metadata/labels/labweaver.io~1gpu-plugin-managed"},
            {"op": "remove", "path": "/metadata/annotations/labweaver.io~1gpu-plugin-installation-id"},
        ])

    def test_kubevirt_mdev_configuration_renders_node_scoped_api_shape(self) -> None:
        defaults = load_yaml(ROOT / "deploy/ansible/roles/kubevirt/defaults/main.yml")
        tasks = load_yaml(ROOT / "deploy/ansible/roles/kubevirt/tasks/main.yml")
        baseline = task_named(tasks, "Forbid software emulation for KubeVirt workloads")
        configure = task_named(tasks, "Configure explicitly selected KubeVirt mediated devices")
        self.assertNotIn("apply", baseline["kubernetes.core.k8s"])
        definition = configure["kubernetes.core.k8s"]["definition"]
        payload = render_definition(
            definition,
            labweaver_installation_id=INSTALLATION,
            kubevirt_permitted_mediated_devices=[
                {
                    "mdevNameSelector": "nvidia-195",
                    "resourceName": "nvidia.com/grid-v100dx-2q",
                    "externalResourceProvider": True,
                }
            ],
            kubevirt_mediated_device_types=[],
            kubevirt_mediated_devices_configuration=[
                {
                    "nodeSelector": {"labweaver.io/gpu-vgpu": "v100"},
                    "mediatedDeviceTypes": ["nvidia-195"],
                }
            ],
        )
        self.assertEqual(payload['metadata']['annotations']['labweaver.io/installation-id'], INSTALLATION)
        configuration = payload["spec"]["configuration"]

        self.assertEqual(defaults["kubevirt_permitted_mediated_devices"], [])
        self.assertEqual(defaults["kubevirt_mediated_device_types"], [])
        self.assertEqual(
            configuration["permittedHostDevices"]["mediatedDevices"][0]["resourceName"],
            "nvidia.com/grid-v100dx-2q",
        )
        self.assertEqual(
            configuration["mediatedDevicesConfiguration"],
            {
                "mediatedDeviceTypes": [],
                "nodeMediatedDeviceTypes": [
                    {
                        "nodeSelector": {"labweaver.io/gpu-vgpu": "v100"},
                        "mediatedDeviceTypes": ["nvidia-195"],
                    }
                ]
            },
        )
        self.assertNotIn("apply", configure["kubernetes.core.k8s"])
        self.assertIn(
            "kubevirt_permitted_mediated_devices | length > 0",
            configure["when"],
        )



if __name__ == "__main__":
    unittest.main()
