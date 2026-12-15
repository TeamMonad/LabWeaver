"""Offline VPN transitions. jsonpatch executes the actual RFC 6902 operations."""
import copy
from datetime import datetime, timezone
import json
from pathlib import Path
import sys
import unittest
from unittest import mock

import jsonpatch
import yaml

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent))
import cluster_backup as backup
import cluster_tailnet as tailnet
import cluster_vpn_upgrade as upgrade


PINS = yaml.safe_load(Path(__file__).with_name('versions.lock.yml').read_text())['platform_container_images']
REGISTRY = PINS['restic'].split('/')[0]
BASE = [PINS['headscale'], PINS['tailscale']]
OLD = (PINS['restic'].replace(':0.19.1-site@', '@'), REGISTRY + '/labweaver/migration@sha256:' + 'a'*64)
NEW = (PINS['restic'], REGISTRY + '/labweaver/migration@sha256:' + 'b'*64)


def sidecars(digit):
    return {mode: {REGISTRY + '/labweaver/' + component + '@sha256:' + digit*64}
            for mode, component in tailnet.COMPONENTS.items()}


def install(obj, manager, fields):
    obj['metadata'].update(uid='uid-'+obj['kind'], resourceVersion='87', managedFields=[{
        'manager': manager, 'operation': 'Update', 'fieldsV1': {'f:spec': fields},
    }])
    return obj


def legacy(stage='dev', with_sidecars=True):
    # Operator-maintained dev start: the backup arm still contains *six*
    # images after adding the two narrowly named VPN sidecars. The existing
    # restic image has the locked digest but not its mirror tag.
    images = sidecars('c') if with_sidecars else {}
    expression = (tailnet.ordinary_fence(BASE, images) + ' || '
                  "(has(object.metadata.labels) && 'labweaver.io/backup' in object.metadata.labels && "
                  "object.metadata.labels['labweaver.io/backup'] == 'true' && variables.containers.all(c, c.image in "
                  + json.dumps([*BASE, upgrade.UPSTREAM, PINS['pi_base'], OLD[1], OLD[0]]) + '))')
    policy, binding = upgrade.objects(stage, expression)
    policy['spec']['validations'][0]['message'] = 'VPN namespace Pods may only run the pinned Headscale and Tailscale images.'
    policy['spec']['matchConstraints'].update(matchPolicy='Equivalent', namespaceSelector={}, objectSelector={})
    policy['spec']['matchConstraints']['resourceRules'][0]['scope'] = '*'
    fields = {'f:jobTemplate': {'f:spec': {'f:template': {'f:spec': {
        'f:containers': {'k:{"name":"restic"}': {'f:image': {}}},
        'f:initContainers': {'k:{"name":"sqlite-backup"}': {'f:image': {}}},
    }}}}}
    return (install(policy, upgrade.MANAGER if with_sidecars else 'kubectl-patch', {'f:validations': {}}),
            install(binding, upgrade.MANAGER, {}),
            install(backup.headscale_cronjob(stage, 'control', *OLD), 'kubectl-patch', fields))


def validation(pairs, sides):
    return [{'expression': tailnet.image_fence('dev', BASE, pairs, sides), 'message': upgrade.OLD_MESSAGE}]


class VpnUpgradeTests(unittest.TestCase):
    def setUp(self):
        self.policy, self.binding, self.cron = legacy()
        self.sides = sidecars('c')
        self.bridge = validation({OLD, NEW}, self.sides)

    def read(self, policy, current=OLD):
        return upgrade.recognize(policy, 'dev', REGISTRY, PINS, current)

    def test_dev_sidecar_only_start_and_restart_on_either_side_of_cron_patch(self):
        original, binding = upgrade.objects('dev', '')
        upgrade.validate_policy(self.policy, original)
        upgrade.validate_policy(self.binding, binding)
        self.assertEqual(self.read(self.policy), (self.sides, {OLD}, True))
        patch, managers = upgrade.changes(self.cron, NEW)
        with self.assertRaisesRegex(ValueError, 'operator-managed'):
            upgrade.require_authority(managers, False)
        policy_patch, _ = upgrade.changes(self.policy, self.bridge)
        intermediate = jsonpatch.apply_patch(self.policy, policy_patch)
        self.assertEqual(self.read(intermediate), (self.sides, {OLD, NEW}, False))
        self.assertEqual(intermediate['spec']['validations'][0]['message'], upgrade.OLD_MESSAGE)
        migrated = jsonpatch.apply_patch(self.cron, patch)
        self.assertEqual(migrated['spec'], backup.headscale_cronjob('dev', 'control', *NEW)['spec'])
        after = upgrade.cron_pair(migrated, self.cron)
        self.assertEqual(self.read(intermediate, after)[1], {OLD, NEW})
        final_patch, _ = upgrade.changes(intermediate, validation({NEW}, self.sides))
        final = jsonpatch.apply_patch(intermediate, final_patch)
        self.assertEqual(self.read(final, after), (self.sides, {NEW}, False))
        with self.assertRaises(ValueError):
            self.read(final, OLD)
        self.assertEqual(upgrade.changes(migrated, NEW), ([], {}))
        self.assertEqual(upgrade.changes(final, validation({NEW}, self.sides)), ([], {}))

    def test_legacy_all_stages_and_no_unconditional_takeover(self):
        for stage in ('dev', 'test', 'prod'):
            policy, binding, cron = legacy(stage, with_sidecars=False)
            expected, scope = upgrade.objects(stage, '')
            upgrade.validate_policy(policy, expected)
            upgrade.validate_policy(binding, scope)
            self.assertEqual(upgrade.recognize(policy, stage, REGISTRY, PINS, OLD), ({}, {OLD}, True))
            _, managers = upgrade.changes(policy, validation({NEW}, {}))
            with self.assertRaises(ValueError):
                upgrade.require_authority(managers, False)
            for manager in ('kubectl-edit', 'foreign-controller'):
                cron['metadata']['managedFields'][0]['manager'] = manager
                with self.assertRaisesRegex(ValueError, 'field manager'):
                    upgrade.changes(cron, NEW)

    def test_patch_refuses_identity_revision_stage_label_and_old_value_drift(self):
        for obj, target in ((self.cron, NEW), (self.policy, self.bridge)):
            patch, _ = upgrade.changes(obj, target)
            for field in ('uid', 'resourceVersion', 'labels'):
                changed = copy.deepcopy(obj)
                if field == 'labels':
                    changed['metadata'][field][upgrade.STAGE] = 'prod'
                else:
                    changed['metadata'][field] = 'changed'
                with self.assertRaises(jsonpatch.JsonPatchTestFailed):
                    jsonpatch.apply_patch(changed, patch)
            changed = copy.deepcopy(obj)
            if obj['kind'] == upgrade.VAP:
                changed['spec']['validations'][0]['expression'] += ' || true'
            else:
                changed['spec']['jobTemplate']['spec']['template']['spec']['initContainers'][0]['image'] = PINS['pi_base']
            with self.assertRaises(jsonpatch.JsonPatchTestFailed):
                jsonpatch.apply_patch(changed, patch)

    def test_approval_bound_to_source_target_cluster_and_stage(self):
        plan = {'stage': 'dev', 'clusterUid': 'cluster-a', 'policy': upgrade.Upgrade.identity(self.policy),
                'cronJob': upgrade.Upgrade.identity(self.cron), 'newPair': list(NEW)}
        approval = {'approved': True, 'plan': plan}
        for other in (dict(plan, stage='test'), dict(plan, clusterUid='cluster-b'), dict(plan, newPair=list(OLD)),
                      dict(plan, cronJob=dict(plan['cronJob'], resourceVersion='88'))):
            with self.assertRaises(ValueError):
                upgrade.reviewed(other, approval)
        for approved in (False, 1, 'yes'):
            with self.assertRaises(ValueError):
                upgrade.reviewed(plan, {'approved': approved, 'plan': plan})

    def test_reject_expression_injection_mixed_backup_pairs_and_cross_namespace_bindings(self):
        expression = self.bridge[0]['expression']
        for old, replacement in [("== 'true'", "!= 'false'"), ("== 'dev'", "== 'prod'"),
                                 ("== 'access-router'", "!= ''"), ('tailnet-dns-config', 'custom-init'),
                                 ("== 'sqlite-backup'", "!= 'other'"), ('size() == 1', 'size() > 0'),
                                 (NEW[1], 'untrusted.invalid/migration@sha256:'+'b'*64)]:
            policy = copy.deepcopy(self.policy)
            policy['spec']['validations'][0]['expression'] = expression.replace(old, replacement)
            with self.assertRaises(ValueError):
                self.read(policy)
        widened = copy.deepcopy(self.binding)
        widened['spec']['matchResources']['namespaceSelector']['matchExpressions'][0]['values'].append('lw-test-vpn')
        with self.assertRaises(ValueError):
            upgrade.validate_policy(widened, self.binding)
        policy = copy.deepcopy(self.policy)
        policy['spec']['validations'] = self.bridge
        with self.assertRaises(ValueError):
            self.read(policy, (OLD[0], NEW[1]))
        policy['spec']['failurePolicy'] = 'Ignore'
        with self.assertRaises(ValueError):
            upgrade.validate_policy(policy, self.policy)

    def test_reject_untrusted_old_images_container_layouts_and_unreleased_build(self):
        for pair in ((OLD[0]+'f', OLD[1]), (OLD[0], 'docker.io/migration:latest'),
                     (OLD[0], 'external.example/labweaver/migration@sha256:'+'a'*64)):
            with self.assertRaises(ValueError):
                upgrade.trusted_pair(pair, REGISTRY, PINS)
        cron = copy.deepcopy(self.cron)
        cron['spec']['jobTemplate']['spec']['template']['spec']['containers'].append({'name': 'extra'})
        with self.assertRaises(ValueError):
            upgrade.cron_pair(cron, self.cron)
        images = {tailnet.COMPONENTS[k]: next(iter(v)) for k, v in self.sides.items()}
        release = {'images': {**images, 'migration': NEW[1]}, 'features': 'full', 'sourceCommit': 'd'*40}
        pod = {'metadata': {'annotations': {'labweaver.io/source-commit': 'd'*40}},
               'spec': {'containers': [{'name': 'service', 'image': images['resource-service']}]}}
        deployed = {'spec': {'template': pod}}
        selected, migration = tailnet.release_images(release, REGISTRY, deployed)
        self.assertEqual((upgrade.pins_for(selected), migration), (self.sides, NEW[1]))
        with self.assertRaises(ValueError):
            tailnet.release_images(dict(release, sourceCommit='e'*40), REGISTRY, deployed)
        pod['spec']['containers'][0]['image'] = NEW[1]
        with self.assertRaises(ValueError):
            tailnet.release_images(release, REGISTRY, deployed)

    def test_pending_job_even_without_active_status_and_in_flight_pod_block_cutover(self):
        now = datetime(2026, 12, 1, 3, 5, tzinfo=timezone.utc)
        job = {'metadata': {'ownerReferences': [{'uid': self.cron['metadata']['uid']}]},
               'spec': {'template': {}}, 'status': {'succeeded': 1}}
        pod = {'metadata': {'labels': {upgrade.LABEL: 'true'}}, 'status': {'phase': 'Pending'}}
        for jobs, pods, instant in (([job], [], now), ([], [pod], now), ([], [], now.replace(minute=53))):
            with self.assertRaises(ValueError):
                upgrade.quiet(self.cron, jobs, pods, instant)
        self.cron['status'] = {'lastScheduleTime': '2026-11-30T23:59:00Z'}
        with self.assertRaisesRegex(ValueError, 'scheduling window'):
            upgrade.quiet(self.cron, [], [], now.replace(hour=0, minute=1))
        self.cron['status'] = {'active': [{'name': 'headscale-backup'}]}
        with self.assertRaises(ValueError):
            upgrade.quiet(self.cron, [], [], now)

    def test_resume_requires_all_replicas_and_never_authorizes_a_third_digest(self):
        previous, new = self.sides, sidecars('d')
        bridge = upgrade.handoff(previous, previous, new, False)
        self.assertEqual(bridge, upgrade.merge(previous, new))
        self.assertEqual(upgrade.handoff(bridge, new, new, False), bridge)
        with self.assertRaises(ValueError):
            upgrade.handoff(bridge, bridge, new, True)
        with self.assertRaises(ValueError):
            upgrade.handoff(bridge, bridge, sidecars('e'), False)
        with self.assertRaises(ValueError):
            upgrade.handoff(new, previous, new, False)

    def probe_upgrade(self):
        upgrade_run = upgrade.Upgrade.__new__(upgrade.Upgrade)
        upgrade_run.stage, upgrade_run.ns = 'dev', 'lw-dev-vpn'
        upgrade_run.base, upgrade_run.message = BASE, upgrade.OLD_MESSAGE
        upgrade_run.policy, upgrade_run.binding, _ = legacy()
        expected = copy.deepcopy(upgrade_run.policy)
        expected['metadata'].update(uid='uid-vap', generation=4, resourceVersion='103')
        expected['spec']['validations'] = copy.deepcopy(self.bridge)
        upgrade_run.vap = copy.deepcopy(expected)
        upgrade_run.read = lambda target: copy.deepcopy(expected)
        return upgrade_run, expected

    def denial(self, policy='lw-dev-vpn-pods', binding='lw-dev-vpn-pods',
               message=upgrade.OLD_MESSAGE):
        return ('The pods "vpn-admission-x" is invalid: : ValidatingAdmissionPolicy \''
                + policy + "\' with binding '" + binding + "' denied request: " + message + '\n')

    def test_probe_waits_for_confirmed_vap_cache_after_cas_denial(self):
        upgrade_run, _ = self.probe_upgrade()
        calls, sleeps, state = [], [], {'now': 100.0}
        detail = ('Error from server (Forbidden): pods "vpn-admission-x" is forbidden: '
                  + self.denial().split(': : ', 1)[1])
        denials = upgrade.parse_admission_denials(detail)
        self.assertEqual(denials, ({"policy": "lw-dev-vpn-pods", "binding": "lw-dev-vpn-pods",
                                    "message": upgrade.OLD_MESSAGE},))

        def kube(*args, data=None):
            calls.append(args)
            if len(calls) == 1:
                raise upgrade.CommandFailure('kubectl', 1, 'failure-vpn-upgrade.json',
                                             admission_denials=denials)

        def sleep(seconds):
            sleeps.append(seconds)
            state['now'] += seconds

        upgrade_run.kube = kube
        with mock.patch.object(upgrade.time, 'monotonic', lambda: state['now']), \
                mock.patch.object(upgrade.time, 'sleep', sleep):
            upgrade_run.probe({OLD, NEW}, self.sides, cas=True)
        self.assertEqual(len(calls), 5)
        self.assertEqual(sleeps, [1])

    def test_parse_admission_denials_ignores_rbac_forbidden_errors(self):
        rbac = ('Error from server (Forbidden): pods "vpn-admission-x" is forbidden: '
                'User "lw" cannot create resource "pods" in API group "" in the namespace "lw-dev-vpn"')
        self.assertEqual(upgrade.parse_admission_denials(rbac), ())
        actual = ('The pods "vpn-admission-sh5tn" is invalid: : ValidatingAdmissionPolicy '
                  "'lw-test-vpn-pods' with binding 'lw-test-vpn-pods' denied request: "
                  + upgrade.OLD_MESSAGE + '\n')
        self.assertEqual(upgrade.parse_admission_denials(actual),
                         ({"policy": "lw-test-vpn-pods", "binding": "lw-test-vpn-pods",
                           "message": upgrade.OLD_MESSAGE},))

    def test_probe_does_not_swallow_non_cache_or_unconfirmed_errors(self):
        upgrade_run, _ = self.probe_upgrade()
        calls, sleeps, state = [], [], {'now': 100.0}

        def sleep(seconds):
            sleeps.append(seconds)
            state['now'] += seconds

        rbac = ('Error from server (Forbidden): pods "vpn-admission-x" is forbidden: '
                'User "lw" cannot create resource "pods" in API group "" in the namespace "lw-dev-vpn"')

        def forbidden(*args, data=None):
            calls.append(args)
            raise upgrade.CommandFailure('kubectl', 1, 'failure-vpn-upgrade.json',
                                         admission_denials=upgrade.parse_admission_denials(rbac))

        upgrade_run.kube = forbidden
        with mock.patch.object(upgrade.time, 'monotonic', lambda: state['now']), \
                mock.patch.object(upgrade.time, 'sleep', sleep):
            with self.assertRaises(upgrade.CommandFailure):
                upgrade_run.probe({OLD, NEW}, self.sides, cas=True)
        self.assertEqual((len(calls), sleeps), (1, []))

        upgrade_run, _ = self.probe_upgrade()
        calls.clear()
        denial = upgrade.parse_admission_denials(self.denial())

        def fresh_denial(*args, data=None):
            calls.append(args)
            raise upgrade.CommandFailure('kubectl', 1, 'failure-vpn-upgrade.json',
                                         admission_denials=denial)

        upgrade_run.kube = fresh_denial
        with mock.patch.object(upgrade.time, 'monotonic', lambda: state['now']), \
                mock.patch.object(upgrade.time, 'sleep', sleep):
            with self.assertRaises(upgrade.CommandFailure):
                upgrade_run.probe({OLD, NEW}, self.sides, cas=False)
        self.assertEqual((len(calls), sleeps), (1, []))

    def test_probe_rejects_policy_change_or_mismatch_without_retry_and_is_bounded(self):
        upgrade_run, expected = self.probe_upgrade()
        calls, sleeps, state = [], [], {'now': 100.0}

        def sleep(seconds):
            sleeps.append(seconds)
            state['now'] += seconds

        changed = copy.deepcopy(expected)
        changed['metadata']['generation'] = 5
        upgrade_run.read = lambda target: copy.deepcopy(changed)

        denial = upgrade.parse_admission_denials(self.denial())

        def denial_error(*args, data=None):
            calls.append(args)
            raise upgrade.CommandFailure('kubectl', 1, 'failure-vpn-upgrade.json',
                                         admission_denials=denial)

        upgrade_run.kube = denial_error
        with mock.patch.object(upgrade.time, 'monotonic', lambda: state['now']), \
                mock.patch.object(upgrade.time, 'sleep', sleep):
            with self.assertRaises(upgrade.CommandFailure):
                upgrade_run.probe({OLD, NEW}, self.sides, cas=True)
        self.assertEqual((len(calls), sleeps), (1, []))

        upgrade_run, expected = self.probe_upgrade()
        wrong = copy.deepcopy(expected)
        wrong['spec']['validations'][0]['message'] = upgrade.MESSAGE
        upgrade_run.read = lambda target: copy.deepcopy(wrong)
        calls.clear()
        upgrade_run.kube = denial_error
        with mock.patch.object(upgrade.time, 'monotonic', lambda: state['now']), \
                mock.patch.object(upgrade.time, 'sleep', sleep):
            with self.assertRaises(upgrade.CommandFailure):
                upgrade_run.probe({OLD, NEW}, self.sides, cas=True)
        self.assertEqual((len(calls), sleeps), (1, []))

        upgrade_run, _ = self.probe_upgrade()
        calls.clear()
        upgrade_run.kube = denial_error
        with mock.patch.object(upgrade.time, 'monotonic', lambda: state['now']), \
                mock.patch.object(upgrade.time, 'sleep', sleep):
            with self.assertRaises(upgrade.CommandFailure):
                upgrade_run.probe({OLD, NEW}, self.sides, cas=True)
        self.assertEqual(len(calls), 46)
        self.assertEqual(len(sleeps), 45)

    def test_final_narrow_probe_uses_confirmed_cas_retry_path(self):
        upgrade_run, _ = self.probe_upgrade()
        upgrade_run.target = NEW
        upgrade_run.binding = upgrade_run.bound = upgrade_run.cron = upgrade_run.previous = {}
        upgrade_run.unchanged = lambda target, previous: None
        upgrade_run.jobsafe = lambda: None
        desired = upgrade_run.validations({NEW}, self.sides)
        upgrade_run.vap = {'metadata': {'uid': 'uid-vap', 'generation': 4},
                           'spec': {'validations': validation({OLD}, self.sides)}}
        observed = []

        def patch(obj, target, dry_run=False):
            if dry_run:
                return copy.deepcopy(obj)
            updated = copy.deepcopy(obj)
            updated['metadata']['generation'] = 5
            updated['spec']['validations'] = copy.deepcopy(target)
            return updated

        def observe(expected):
            upgrade_run.vap = copy.deepcopy(expected)

        upgrade_run.patch = patch
        upgrade_run.observe = observe
        upgrade_run.probe = lambda pairs, modes, cas=False: observed.append((pairs, modes, cas))
        upgrade_run.narrow(desired, self.sides)
        self.assertEqual(observed, [({NEW}, self.sides, True)])


if __name__ == '__main__':
    unittest.main()
