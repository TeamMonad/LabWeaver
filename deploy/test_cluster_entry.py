"""Offline safety checks for the shared hostNetwork entry."""
import copy
import json
import os
import subprocess
import sys
import tempfile
import unittest
from datetime import datetime, timezone
from pathlib import Path

import yaml

sys.path.insert(0, str(Path(__file__).resolve().parent))
import cluster_entry as entry
import cluster_keycloak_entry as identity
import cluster_keycloak_workload as workload
from cluster_site import ROOT, Site


class EntryTests(unittest.TestCase):
    def setUp(self):
        self.site = Site(yaml.safe_load((ROOT / 'deploy/site.example.yaml').read_text()))
        self.source = self.site.local_node['address']
        self.vips = {'dev': '198.51.100.141', 'test': '198.51.100.142', 'prod': '198.51.100.143',
                     'keycloak': '198.51.100.144'}
        legacy = entry.template(self.site, self.vips, self.source, ()).replace(' source ' + self.source, '')
        self.cm = {'metadata': {'uid': 'retained', 'resourceVersion': '91'}, 'data': {'haproxy.cfg': legacy}}

    def transition(self, stage, requested, action='entry-switch', approved=None):
        return entry.plan(self.cm, self.site, self.vips, self.source, stage, action, requested,
                          approved or entry.revision(self.cm))

    def test_one_stage_at_a_time_preserves_legacy_keycloak_and_fallback(self):
        previous = self.cm['data']['haproxy.cfg']
        self.assertIn('198.51.100.144:443 send-proxy-v2\n', previous)
        canonical = lambda stages: entry.template(self.site, self.vips, self.source, stages)
        current, probes, dev = self.transition('dev', None, 'entry-prepare')
        self.assertEqual((current, probes), ([], ['dev']))
        self.assertEqual(self.transition('dev', ['dev'])[2], dev)
        self.assertEqual(dev, canonical(('dev',)))
        self.assertIn('server gateway 198.51.100.144:443 send-proxy-v2 source ' + self.source + '\n', dev)
        self.assertIn('server gateway 198.51.100.141:443 send-proxy-v2 source ' + self.source + '\n', dev)
        self.cm['data']['haproxy.cfg'] = dev
        current, probes, test = self.transition('test', ['dev', 'test'], 'entry-check')
        self.assertEqual((current, probes), (['dev'], ['dev', 'test']))
        self.assertEqual(test, canonical(('dev', 'test')))
        self.assertNotIn('198.51.100.143:443', test)
        self.cm['data']['haproxy.cfg'] = test
        self.assertEqual(self.transition('test', ['dev'])[2], dev)
        self.cm['data']['haproxy.cfg'] = dev
        self.assertEqual(self.transition('dev', [])[2], canonical(()))

    def test_preflight_source_only_lets_non_proxy_shared_gateway_choose_source(self):
        gateway = self.site.gateway_vip
        self.assertIsNone(entry.preflight_source(gateway, gateway, self.source, False))
        self.assertEqual(entry.preflight_source(gateway, gateway, self.source, True), (self.source, 0))
        for vip in self.vips.values():
            self.assertEqual(entry.preflight_source(vip, gateway, self.source, False), (self.source, 0))

    def test_legacy_proxy_sources_are_canonicalized_without_weakening_validation(self):
        legacy_dev = entry.template(self.site, self.vips, self.source, ('dev',)).replace(
            ' source ' + self.source, '')
        self.cm['data']['haproxy.cfg'] = legacy_dev
        self.assertEqual(self.transition('dev', ['dev'], 'entry-switch')[2],
                         entry.template(self.site, self.vips, self.source, ('dev',)))
        # A wrong explicit source is drift, not another compatible legacy line.
        wrong = self.cm['data']['haproxy.cfg'].replace(
            'server gateway 198.51.100.144:443 send-proxy-v2\n',
            'server gateway 198.51.100.144:443 send-proxy-v2 source 203.0.113.99\n')
        self.cm['data']['haproxy.cfg'] = wrong
        with self.assertRaises(ValueError):
            self.transition('dev', [], 'entry-prepare')

    def test_no_implicit_or_wrong_stage_cutover(self):
        for stage, selected in [('dev', None), ('test', ['dev']), ('prod', ['dev', 'test', 'prod']),
                                ('dev', ['test']), ('dev', ['dev', 'prod']), ('dev', ['dev', 'dev'])]:
            with self.assertRaises(ValueError):
                self.transition(stage, selected)
        self.cm['data']['haproxy.cfg'] = self.transition('dev', ['dev'])[2]
        with self.assertRaises(ValueError):
            self.transition('test', [])
        with self.assertRaises(ValueError):
            self.transition('prod', ['dev'], 'entry-prepare')

    def test_check_must_not_report_success_without_probing_the_requested_portal(self):
        with self.assertRaises(ValueError):
            self.transition('dev', [], 'entry-check')
        self.cm['data']['haproxy.cfg'] = self.transition('dev', ['dev'])[2]
        with self.assertRaises(ValueError):
            self.transition('test', ['dev'], 'entry-check')
        self.assertEqual(self.transition('test', ['dev', 'test'], 'entry-check')[1], ['dev', 'test'])

    def test_drift_and_stale_approvals_block_even_preparation(self):
        approved = entry.revision(self.cm)
        for stale in ('other:91:', 'retained:90:', 'retained:91:000'):
            with self.assertRaises(ValueError):
                self.transition('dev', [], 'entry-prepare', stale + approved.split(':')[-1])
        initial = self.cm['data']['haproxy.cfg']
        for old, new in [('0.0.0.0:443', '0.0.0.0:443 accept-proxy'),
                         ('198.51.100.144:443', '198.51.100.143:443'),
                         ('198.51.100.140:443', '198.51.100.140:443 send-proxy-v2')]:
            self.cm['data']['haproxy.cfg'] = initial.replace(old, new)
            with self.assertRaises(ValueError):
                self.transition('dev', [], 'entry-prepare')
        self.cm['metadata']['annotations'] = {entry.RELOADED: entry.digest(initial)}
        self.cm['data']['haproxy.cfg'] = initial + '# changed independently\n'
        with self.assertRaises(ValueError):
            self.transition('dev', [], 'entry-prepare')


class KeycloakEntryTests(unittest.TestCase):
    source = '203.0.113.10'
    vip = '198.51.100.144'

    def setUp(self):
        self.service = {
            'metadata': {'name': 'keycloak-public', 'namespace': 'lw-identity',
                         'uid': 'retained', 'resourceVersion': '31',
                         'annotations': {'labweaver.io/managed-by': 'v3-bootstrap', 'metallb.io/loadBalancerIPs': self.vip}},
            'spec': {'type': 'LoadBalancer', 'selector': {'app': 'keycloak'}, 'externalTrafficPolicy': 'Cluster',
                     'allocateLoadBalancerNodePorts': True, 'internalTrafficPolicy': 'Cluster',
                     'ports': [{'name': 'https', 'port': 443, 'targetPort': 8443, 'protocol': 'TCP', 'nodePort': 31000}]},
            'status': {'loadBalancer': {'ingress': [{'ip': self.vip}]}},
        }

    def test_rollback_never_restores_unrestricted_vip_or_application_nodeport(self):
        with self.assertRaises(ValueError):
            identity.service_changes(self.service, self.vip, self.source, rollback=True)
        spec = self.service['spec']
        spec.update(externalTrafficPolicy='Local', allocateLoadBalancerNodePorts=False,
                    loadBalancerSourceRanges=[self.source + '/32'], healthCheckNodePort=32001)
        del spec['ports'][0]['nodePort']
        self.assertEqual(identity.service_changes(self.service, self.vip, self.source), [])
        changes = identity.service_changes(self.service, self.vip, self.source, rollback=True)
        self.assertEqual(changes, [{'op': 'replace', 'path': '/spec/externalTrafficPolicy', 'value': 'Cluster'},
                                   {'op': 'remove', 'path': '/spec/healthCheckNodePort'}])
        # Older Kubernetes Services can retain a NodePort after allocation is disabled.
        spec['ports'][0]['nodePort'] = 31000
        self.assertEqual(identity.service_changes(self.service, self.vip, self.source),
                         [{'op': 'remove', 'path': '/spec/ports/0/nodePort'}])

    def test_wrong_vip_or_inverted_source_filter_is_not_an_approved_transition(self):
        with self.assertRaises(ValueError):
            identity.service_changes(self.service, '198.51.100.141', self.source)
        self.service['metadata']['annotations']['service.cilium.io/src-ranges-policy'] = 'deny'
        with self.assertRaises(ValueError):
            identity.service_changes(self.service, self.vip, self.source)

    def test_extra_exposure_or_a_pod_grant_blocks_release(self):
        internal = {'metadata': {'name': 'keycloak'}, 'spec': {
            'type': 'ClusterIP', 'selector': {'app': 'keycloak'},
            'ports': [{'port': 8443, 'targetPort': 'https', 'protocol': 'TCP'}]}}
        with self.assertRaisesRegex(ValueError, 'second externally exposed'):
            identity.check_services([internal, {'metadata': {'name': 'alternate'}, 'spec': {
                'type': 'NodePort', 'selector': {'app': 'keycloak'}}}], {'app': 'keycloak'})
        internal['spec']['ports'][0]['targetPort'] = 8080
        with self.assertRaisesRegex(ValueError, 'internal Keycloak HTTPS'):
            identity.check_services([internal], {'app': 'keycloak'})
        fence = identity.policy(self.source)
        fence['status'] = {'conditions': [{'type': 'Valid', 'status': 'True'}]}
        with self.assertRaises(ValueError):
            identity.check_policy(fence, '203.0.113.11')
        fence['spec']['ingress'].append({'fromEndpoints': [{}]})
        with self.assertRaises(ValueError):
            identity.check_policy(fence, self.source)

    def test_changed_policy_identity_invalidates_service_approval(self):
        fence = identity.policy(self.source)
        fence['metadata'].update(uid='original', resourceVersion='42')
        approved = identity.revision(self.service, fence, self.source, self.vip)
        fence['metadata']['uid'] = 'replacement'
        self.assertNotEqual(approved, identity.revision(self.service, fence, self.source, self.vip))


class IdentityRolloutTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        site = Site(yaml.safe_load((ROOT / 'deploy/site.example.yaml').read_text()))
        lock = yaml.safe_load((ROOT / 'deploy/versions.lock.yml').read_text())
        cls.offline = {**os.environ, 'KUBECONFIG': os.devnull}
        cls.layouts = workload.layouts(site, lock, lambda cmd, data: subprocess.check_output(
            cmd, input=data, env=cls.offline))

    def deployment(self, mode):
        return {'apiVersion': 'apps/v1', 'kind': 'Deployment',
                'metadata': {'name': 'keycloak', 'namespace': 'lw-identity', 'generation': 1,
                             'uid': '11111111-0000-0000-0000-222222222222', 'resourceVersion': '23',
                             'annotations': {'labweaver.io/managed-by': 'v3-bootstrap',
                                             'meta.helm.sh/release-namespace': 'lw-identity',
                                             'meta.helm.sh/release-name': 'identity'}},
                'spec': copy.deepcopy(self.layouts[mode]),
                'status': {'observedGeneration': 1, 'replicas': 1, 'updatedReplicas': 1,
                           'readyReplicas': 1, 'availableReplicas': 1}}

    def test_local_patch_roundtrip_preserves_tls_and_restores_exact_template(self):
        old = self.deployment('legacy')
        self.assertEqual(self.layouts['legacy']['strategy'], self.layouts['relay']['strategy'])
        self.assertEqual(self.layouts['legacy']['minReadySeconds'], 10)
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / 'identity.json'

            def patch(obj, changes):
                path.write_text(json.dumps(obj))
                return subprocess.run(['kubectl', 'patch', '--local', '-f', path, '--type=json',
                                       '--patch-file=/dev/stdin', '-o', 'json'], env=self.offline,
                                      input=json.dumps(changes).encode(), capture_output=True)

            switch = workload.changes(old, self.layouts, 'relay')
            guarded = json.loads(patch(old, switch).stdout)
            self.assertEqual(workload.mode(guarded, self.layouts), 'relay')
            self.assertEqual(guarded['spec']['strategy']['rollingUpdate'], {'maxUnavailable': 0, 'maxSurge': 1})
            pod = guarded['spec']['template']['spec']
            before = old['spec']['template']['spec']['containers'][0]
            keycloak, relay = pod['containers']
            self.assertEqual(keycloak['envFrom'], before['envFrom'])
            self.assertEqual(keycloak['volumeMounts'], before['volumeMounts'])
            self.assertNotIn('envFrom', relay)
            self.assertEqual([m['name'] for m in relay['volumeMounts']], ['entry-runtime'])
            self.assertIn('--http-host=127.0.0.1', keycloak['args'])
            self.assertIn('--http-management-host=127.0.0.1', keycloak['args'])
            self.assertIn('/health/ready', keycloak['readinessProbe']['exec']['command'][-1])
            self.assertEqual(guarded['metadata']['annotations'][workload.PREVIOUS], workload.digest(old['spec']['template']))
            reverse = workload.changes(guarded, self.layouts, 'legacy')
            restored = json.loads(patch(guarded, reverse).stdout)
            self.assertEqual(restored['spec']['template'], old['spec']['template'])
            self.assertEqual(restored['spec']['strategy']['rollingUpdate'], {'maxUnavailable': 0, 'maxSurge': 1})
            self.assertEqual(restored['spec']['minReadySeconds'], 10)
            self.assertNotIn(workload.PREVIOUS, restored['metadata']['annotations'])
            guarded['metadata']['resourceVersion'] = '24'
            self.assertNotEqual(patch(guarded, reverse).returncode, 0)

    def test_pre_guard_legacy_is_compatible_but_upgrade_guards_strategy_first(self):
        old = self.deployment('legacy')
        old['spec']['strategy'] = copy.deepcopy(workload.DEFAULT_LEGACY_STRATEGY)
        old['spec'].pop('minReadySeconds', None)
        self.assertEqual(workload.mode(old, self.layouts), 'legacy')
        self.assertFalse(workload.guarded(old['spec'], self.layouts))
        unsafe = copy.deepcopy(old)
        unsafe['spec']['strategy'] = {'type': 'RollingUpdate',
                                      'rollingUpdate': {'maxUnavailable': 1, 'maxSurge': 1}}
        with self.assertRaisesRegex(ValueError, 'old ready Pod'):
            workload.mode(unsafe, self.layouts)
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / 'identity.json'
            state = copy.deepcopy(old)
            calls = []

            def kubectl(*args, data=None):
                calls.append(json.loads(data))
                path.write_text(json.dumps(state))
                proc = subprocess.run(['kubectl', 'patch', '--local', '-f', str(path), '--type=json',
                                       '--patch-file=/dev/stdin', '-o', 'json'], env=self.offline,
                                      input=data, capture_output=True)
                self.assertEqual(proc.returncode, 0, proc.stderr.decode())
                result = json.loads(proc.stdout)
                if '--dry-run=server' not in args:
                    state.update(result)
                    state['metadata']['resourceVersion'] = str(int(state['metadata']['resourceVersion']) + 1)
                    state['metadata']['generation'] += 1
                    result = copy.deepcopy(state)
                return json.dumps(result)

            workload.transition(old, self.layouts, 'relay', kubectl, preview=True)
            self.assertFalse(workload.guarded(state['spec'], self.layouts))
            calls.clear()
            result = workload.transition(old, self.layouts, 'relay', kubectl, preview=False)
            self.assertEqual(len(calls), 2)
            self.assertFalse(any(op['path'].startswith('/spec/template') for op in calls[0]),
                             'rollout guard must be committed before the Pod template changes')
            self.assertEqual(calls[0][-2], {'op': 'add', 'path': '/spec/strategy',
                                            'value': self.layouts['relay']['strategy']})
            self.assertEqual(calls[0][-1], {'op': 'add', 'path': '/spec/minReadySeconds', 'value': 10})
            self.assertTrue(any(op['path'] == '/spec/template/spec/containers' for op in calls[1]))
            self.assertEqual(result['spec']['strategy'], self.layouts['relay']['strategy'])
            self.assertEqual(result['spec']['minReadySeconds'], 10)
            self.assertEqual(result['metadata']['annotations'][workload.PREVIOUS],
                             workload.digest(old['spec']['template']))

    def test_fresh_install_or_mixed_rollout_is_not_a_legacy_rollback_receipt(self):
        guarded = self.deployment('relay')
        with self.assertRaisesRegex(ValueError, 'no approved legacy'):
            workload.changes(guarded, self.layouts, 'legacy')
        guarded['status'].update(replicas=2, updatedReplicas=1, readyReplicas=1)
        self.assertFalse(workload.ready(guarded))
        guarded['status'].update(replicas=1, updatedReplicas=0)
        self.assertFalse(workload.ready(guarded))

    def test_untrusted_relay_or_direct_backend_is_neither_recognized_layout(self):
        for index, args in [(0, ['--http-host=0.0.0.0']), (1, ['listen 8443 proxy_protocol;'])]:
            obj = self.deployment('relay')
            obj['spec']['template']['spec']['containers'][index]['args'] = args
            with self.assertRaises(ValueError):
                workload.mode(obj, self.layouts)

    def test_readiness_wait_requires_target_pod_ready_for_min_ready_seconds(self):
        written = self.deployment('relay')
        ready_at = 995.0
        timestamp = datetime.fromtimestamp(ready_at, timezone.utc).isoformat().replace('+00:00', 'Z')
        pod = {
            'metadata': {'name': 'keycloak-new', 'labels': {'app': 'keycloak'}},
            'spec': {'containers': [{'name': 'keycloak'}, {'name': 'entry-peer'}]},
            'status': {'phase': 'Running',
                       'conditions': [{'type': 'Ready', 'status': 'True', 'lastTransitionTime': timestamp}],
                       'containerStatuses': [{'name': 'keycloak', 'ready': True},
                                             {'name': 'entry-peer', 'ready': True}]},
        }
        state = {'now': 1000.0, 'sleeps': []}

        def monotonic():
            return state['now']

        def sleep(seconds):
            state['sleeps'].append(seconds)
            state['now'] += seconds

        def get(kind, name, namespace=None):
            self.assertEqual((kind, name, namespace), ('deployment', 'keycloak', 'lw-identity'))
            return copy.deepcopy(written)

        def kubectl(*args):
            self.assertEqual(args, ('-n', 'lw-identity', 'get', 'pods', '-o', 'json'))
            return json.dumps({'items': [pod]})

        result = identity.wait_ready(get, kubectl, self.layouts, written, 'relay',
                                     timeout=60, interval=1, monotonic=monotonic,
                                     sleep=sleep, now=lambda: state['now'])
        self.assertEqual(result['metadata']['uid'], written['metadata']['uid'])
        self.assertEqual(state['sleeps'], [1, 1, 1, 1, 1])

    def test_readiness_wait_rejects_stale_deployment_ready_with_unready_or_extra_pods(self):
        written = self.deployment('relay')
        old_time = datetime.fromtimestamp(1.0, timezone.utc).isoformat().replace('+00:00', 'Z')
        old_pod = {
            'metadata': {'name': 'keycloak-old', 'labels': {'app': 'keycloak'}},
            'spec': {'containers': [{'name': 'keycloak'}, {'name': 'entry-peer'}]},
            'status': {'phase': 'Running',
                       'conditions': [{'type': 'Ready', 'status': 'True', 'lastTransitionTime': old_time}],
                       'containerStatuses': [{'name': 'keycloak', 'ready': True},
                                             {'name': 'entry-peer', 'ready': True}]},
        }
        new_pod = copy.deepcopy(old_pod)
        new_pod['metadata']['name'] = 'keycloak-new'
        new_pod['status']['conditions'][0]['status'] = 'False'
        state = {'now': 1000.0}

        def sleep(seconds):
            state['now'] += seconds

        def get(kind, name, namespace=None):
            return copy.deepcopy(written)

        def kubectl(*args):
            return json.dumps({'items': [old_pod, new_pod]})

        with self.assertRaisesRegex(ValueError, 'minReadySeconds'):
            identity.wait_ready(get, kubectl, self.layouts, written, 'relay',
                                timeout=2, interval=1, monotonic=lambda: state['now'],
                                sleep=sleep, now=lambda: state['now'])


if __name__ == '__main__':
    unittest.main()
