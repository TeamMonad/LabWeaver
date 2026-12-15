"""Offline checks for the public seed client. No portal, credentials or cluster required."""
from contextlib import redirect_stderr
from io import StringIO
import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from uuid import UUID

import yaml

sys.path.insert(0, str(Path(__file__).resolve().parent))
import cluster_seed as seed
from cluster_site import ROOT, Site
from cluster_service_configs import _builtin_images, _routing_sample, pytorch_p40


class VmSelectionTests(unittest.TestCase):
    def setUp(self):
        lock = yaml.safe_load((ROOT / 'deploy/versions.lock.yml').read_text())
        self.sha = next(d['disk_sha256'] for d in lock['platform_vm_bases'] if d['release'] == 'ubuntu-24.04')
        self.image_id = UUID('f58a7ec2-8f0a-4e36-a0fb-8924771aec2e')
        self.disk = {'imageId': str(self.image_id), 'kind': 'vm_disk', 'projectId': None, 'status': 'ready',
                     'source': {'upload': {'format': 'qcow2', 'sha256': self.sha}},
                     'digest': 'sha256:' + self.sha, 'sizeBytes': 7 << 29,
                     'vmCapabilities': {'defaultUser': 'ubuntu', 'guestAgent': False}}
        self.ubuntu = {'imageId': '019640db-5387-7f24-83d4-c0c984192638', 'kind': 'container', 'status': 'ready',
                       'projectId': None, 'capabilities': {'sudo': 'ok'}, 'source': {'builtin': {'name': 'ubuntu-24.04'}},
                       'digest': 'registry.example.org/labweaver/ubuntu-24.04@sha256:' + 'c' * 64}
        self.device = {'model': 'Tesla V100', 'mode': 'vm_passthrough', 'allocatable': 1}
        self.group = {'name': 'lab', 'nodes': ['worker'], 'gpu': [self.device]}
        self.capability = {'mode': 'vm_passthrough', 'available': True, 'resourceName': 'nvidia.com/Tesla_V100',
                           'profile': '10DE:1DB5', 'id': 'primary/worker/VmPassthrough/nvidia.com/Tesla_V100'}

    def test_locked_hash_and_gpu_inventory_do_not_opt_in(self):
        disk = seed.vm_disk([self.disk], None, {})
        warning = StringIO()
        with redirect_stderr(warning):
            templates = list(seed.builtin_templates(self.ubuntu, None, None, None, disk, [self.group]))
        self.assertIn('--vm-image', warning.getvalue())
        self.assertEqual({r['kind'] for t in templates for r in t['resources']}, {'container', 'task'})

    def test_explicit_disk_allows_ordinary_templates_but_never_auto_enables_passthrough(self):
        disk = seed.vm_disk([self.disk], self.image_id, {})
        with redirect_stderr(StringIO()):
            templates = list(seed.builtin_templates(self.ubuntu, None, None, None, disk, [self.group]))
        vms = [(t, r) for t in templates for r in t['resources'] if r['kind'] == 'vm']
        self.assertEqual({(t['sharedDirectory']['backing'], tuple(m['kind'] for m in t['resources']))
                          for t, _ in vms},
                         {('local', ('vm',)), ('local', ('container', 'vm')), ('network', ('vm',))})
        for _, vm in vms:
            self.assertEqual(vm['spec']['imageId'], str(self.image_id))
            self.assertEqual(vm['spec']['systemDiskGiB'], 20)
            self.assertNotIn('gpu', vm['spec'])

    def test_separate_driver_disk_only_changes_the_verified_v100_guest(self):
        driver_id = UUID('e04a7b2d-28a5-4358-81ba-ee9fc57baff7')
        image = {**self.disk, 'imageId': str(driver_id), 'sizeBytes': 24 << 30}
        driver = seed.vm_disk([self.disk, image], driver_id, {}, option='--v100-image')
        with redirect_stderr(StringIO()):
            templates = seed.builtin_templates(self.ubuntu, None, None, None, self.disk, [self.group],
                                               v100_disk=driver, verified_v100_group='lab')
            specs = [r['spec'] for t in templates for r in t['resources'] if r['kind'] == 'vm']
        gpu, = [s for s in specs if 'gpu' in s]
        self.assertEqual((gpu['imageId'], gpu['systemDiskGiB']), (str(driver_id), 24))
        self.assertEqual([s['imageId'] for s in specs if 'gpu' not in s], [str(self.image_id)] * 3)
        with self.assertRaisesRegex(seed.SeedError, '--v100-image'):
            seed.vm_disk([{**image, 'projectId': 'private'}], driver_id, {}, option='--v100-image')

    def test_restricted_disk_stays_exclusive_to_the_routing_flow(self):
        restricted = {**self.disk, 'vmCapabilities': {'defaultUser': 'lw-student', 'guestAgent': False}}
        grant = {'imageSha256': self.sha, 'templateVersionId': '019640db-5387-7f24-83d4-c0c984192637',
                 'graderDigest': 'registry.example.org/labweaver/grader-templates@sha256:' + 'b' * 64}
        for disk, config in [(restricted, {}), (self.disk, {'routingSample': {'test': grant}})]:
            with self.assertRaisesRegex(seed.SeedError, '限权教学盘'):
                seed.vm_disk([disk], self.image_id, config)
        teaching = seed.routing_template([restricted], self.sha, self.ubuntu)
        self.assertEqual({r['name'] for r in teaching['resources'] if r['kind'] == 'vm'},
                         {'client', 'router', 'server'})

    def test_private_stale_or_mismatched_disk_cannot_be_selected(self):
        for change in ({'projectId': 'private'}, {'status': 'disabled'}, {'source': {'lxc': {}}},
                       {'digest': 'sha256:' + 'a' * 64}, {'sizeBytes': None}, {'imageId': self.ubuntu['imageId']}):
            with self.assertRaises(seed.SeedError):
                seed.vm_disk([{**self.disk, **change}], self.image_id, {})

    def test_v100_requires_the_verified_group_nodes_exact_pci_mapping_and_available_capability(self):
        caps = {'clusterId': 'primary', 'gpu': [self.capability]}
        for change in ({'name': 'other'}, {'nodes': ['other']},
                       {'gpu': [{**self.device, 'model': 'Tesla V100S'}]},
                       {'gpu': [self.device, {**self.device, 'model': 'P40'}]},
                       {'gpu': [{**self.device, 'allocatable': 0}]}):
            with self.assertRaises(seed.SeedError):
                seed.verify_v100_group('lab', [{**self.group, **change}], caps)
        for change in ({'available': False}, {'profile': '10DE:1DB6'}, {'mode': 'exclusive'},
                       {'resourceName': 'nvidia.com/Tesla_V100S'}):
            with self.assertRaises(seed.SeedError):
                seed.verify_v100_group('lab', [self.group], {**caps, 'gpu': [{**self.capability, **change}]})
        seed.verify_v100_group('lab', [self.group], caps)
        with redirect_stderr(StringIO()):
            templates = seed.builtin_templates(self.ubuntu, None, None, None, self.disk, [self.group],
                                               verified_v100_group='lab')
            passthrough, = [r['spec'] for t in templates for r in t['resources'] if r['spec'].get('gpu')]
        self.assertEqual(passthrough['nodeGroup'], 'lab')
        self.assertEqual(passthrough['imageId'], str(self.image_id))
        self.assertEqual(passthrough['gpu'], {'mode': 'vm_passthrough', 'count': 1})


class SeedTests(unittest.TestCase):
    def test_portal_must_be_the_exact_target_stage_not_a_prefix(self):
        site = Site(yaml.safe_load((ROOT / 'deploy/site.example.yaml').read_text()))
        origin = site.portal_url('dev')
        for wrong in (origin + '/', origin + '?x', origin + '.example.org', origin.replace('https:', 'http:'),
                      site.portal_url('test'), site.portal_url('prod')):
            with self.assertRaises(seed.SeedError):
                seed.portal(site, 'dev', wrong)

    def test_reject_public_or_symlinked_credential_files(self):
        with tempfile.TemporaryDirectory() as work:
            path = Path(work) / 'token'
            path.write_bytes(b'lwpat_test_only\n')
            path.chmod(0o644)
            with self.assertRaises(seed.SeedError):
                seed.read_pat(path)
            path.chmod(0o600)
            link = path.with_suffix('.link')
            link.symlink_to(path)
            with self.assertRaises(OSError):
                seed.read_pat(link)

    def test_grader_must_be_the_ready_platform_builtin_at_the_site_registry(self):
        name = 'grader-reference'
        registry = 'registry.example.org'
        image = {'kind': 'container', 'status': 'ready', 'projectId': None,
                 'source': {'builtin': {'name': name}}, 'digest': f'{registry}/labweaver/{name}@sha256:' + 'a' * 64}
        others = [{**image, 'projectId': 'private'}, {**image, 'status': 'disabled'},
                  {**image, 'name': name, 'source': {'upload': {}}}]
        self.assertIs(seed.builtin([*others, image], name, registry), image)
        for invalid in (others, [image, image], [{**image, 'digest': 'sha256:' + 'a' * 64}],
                        [{**image, 'digest': image['digest'].replace(registry, 'elsewhere.example.org')}]):
            with self.assertRaises(seed.SeedError):
                seed.builtin(invalid, name, registry)

    def test_full_catalog_requires_its_own_desktop_image_sandbox_never_exposes_it(self):
        registry = 'registry.example.org'
        desktop = 'ubuntu-24.04-desktop'
        names = ('toolbox', 'task-io', 'buildkit', 'ubuntu-24.04', 'ubuntu-24.04-docker',
                 'cuda-check', 'pi', 'grader-reference', 'grader-templates', 'xv6-lab', 'grader-xv6')
        images = {name: f'{registry}/labweaver/{name}@sha256:' + 'a' * 64 for name in names}
        with self.assertRaisesRegex(ValueError, desktop):
            _builtin_images(images, registry, 'full')
        images[desktop] = images['ubuntu-24.04']
        with self.assertRaisesRegex(ValueError, desktop):
            _builtin_images(images, registry, 'full')
        images[desktop] = f'{registry}/labweaver/{desktop}@sha256:' + 'b' * 64
        sandbox = {i['name'] for i in _builtin_images(images, registry, 'sandbox')}
        catalog = {i['name']: i['reference'] for i in _builtin_images(images, registry, 'full')}
        for name in [desktop, 'xv6-lab', 'grader-xv6']:
            self.assertNotIn(name, sandbox)
            self.assertEqual(catalog[name], images[name])

    def test_routing_accounts_for_virt_launcher_and_cdi_without_rounding_each_disk_to_gib(self):
        limits = {'vmCount': 3, 'storageGiB': 74, 'cpu': '5000m', 'memory': '9212Mi'}
        self.assertTrue(seed.routing_capacity(limits))
        for change in ({'vmCount': 2}, {'cpu': '4999m'}, {'memory': '9211Mi'}, {'storageGiB': 73}):
            self.assertFalse(seed.routing_capacity({**limits, **change}))
        # Ordinary 1C/2Gi VMI: match the quota admission captured from a real launcher.
        vm = {'systemDiskGiB': 20, 'cpu': 1, 'memory': '2Gi'}
        self.assertEqual(seed.vm_cost(vm, managed=False)['memory'], 2597553920)
        retained = {'kind': 'vm', 'status': 'stopped', 'spec': vm}
        self.assertFalse(seed.routing_capacity({**limits, 'storageGiB': 96}, [retained]))
        self.assertFalse(seed.routing_capacity({**limits, 'vmCount': 4, 'storageGiB': 94}, [retained]))
        self.assertTrue(seed.routing_capacity({**limits, 'vmCount': 4, 'storageGiB': 95}, [retained]))
        self.assertTrue(seed.routing_capacity(limits, [{**retained, 'status': 'deleted'}]))
        assigned = {**retained, 'resourceId': 'client'}
        self.assertTrue(seed.routing_capacity(limits, [assigned], assigned={'client'}))
        self.assertFalse(seed.routing_capacity(limits, [assigned], assigned={'other'}))

    def test_routing_reuses_only_the_existing_local_workspace_volume(self):
        limits = {'vmCount': 3, 'storageGiB': 74, 'cpu': '5', 'memory': '10Gi'}
        volume = {'kind': 'volume', 'status': 'ready', 'owner': {'ownerService': 'workspace'},
                  'spec': {'diskGiB': 5, 'shared': True, 'backing': 'local'}}
        self.assertTrue(seed.routing_capacity(limits, [volume]))
        self.assertFalse(seed.routing_capacity(limits, [{**volume, 'spec': {'diskGiB': 5, 'shared': False}}]))
        with self.assertRaises(seed.SeedError):
            seed.routing_capacity(limits, [{**volume, 'spec': {**volume['spec'], 'backing': 'network'}}])
        busy = {'kind': 'container', 'status': 'ready', 'spec': {'profile': {'cpu': '1', 'memory': '1Gi', 'diskGiB': 5}}}
        self.assertFalse(seed.routing_capacity({**limits, 'storageGiB': 90}, [busy]))

    def test_routing_checks_individual_approvals_and_does_not_charge_reserved_projects_twice(self):
        course = {'id': 'class', 'billingProjectId': 'payer', 'concurrencyCap': 1}
        payer = {'projectId': 'payer', 'cpu': '6', 'memory': '10Gi', 'storageGiB': 80, 'vmCount': 3}
        personal = {**payer, 'projectId': 'active'}
        approval = {'courseId': 'class', 'coursePoolId': 'pool', 'payerProjectId': 'payer',
                    'approved': True, 'overcommitted': False, 'concurrencyCap': 1, 'limits': payer,
                    'missingIndividualProjects': 0,
                    'students': [{'projectId': 'active', 'limits': personal, 'reserved': True}],
                    'available': {'cpu': '0m', 'memory': '0', 'storageGib': 0, 'vmCount': 0}}
        warning = StringIO()
        with redirect_stderr(warning):
            self.assertEqual(seed.routing_reservations(course, approval), {'payer': payer, 'active': personal})
        self.assertIn('增员', warning.getvalue())
        for change in ({'payerProjectId': 'other'}, {'overcommitted': True}, {'approved': False},
                       {'students': []}, {'missingIndividualProjects': 1}, {'courseId': 'other'},
                       {'students': [{'projectId': 'active', 'limits': {**personal, 'vmCount': 1}, 'reserved': True}]}):
            with self.assertRaises(seed.SeedError):
                seed.routing_reservations(course, {**approval, **change})

    def test_routing_pool_budgets_missing_and_unreserved_students_at_full_distinct_ceilings(self):
        course = {'id': 'class', 'billingProjectId': 'payer', 'concurrencyCap': 1}
        payer = {'projectId': 'payer', 'cpu': '6', 'memory': '10Gi', 'storageGiB': 80, 'vmCount': 3}
        special = {**payer, 'projectId': 'special', 'cpu': '8', 'memory': '12Gi', 'storageGiB': 90, 'vmCount': 4}
        available = {'cpu': '20000m', 'memory': str(32 << 30), 'storageGib': 250, 'vmCount': 10}
        approval = {'courseId': 'class', 'coursePoolId': 'pool', 'payerProjectId': 'payer',
                    'approved': True, 'overcommitted': False, 'concurrencyCap': 1, 'limits': payer,
                    'missingIndividualProjects': 2, 'available': available,
                    'students': [{'projectId': 'special', 'limits': special, 'reserved': False}]}
        with redirect_stderr(StringIO()):
            self.assertEqual(seed.routing_reservations(course, approval)['special'], special)
        for change in ({'cpu': '19999m'}, {'memory': '31Gi'}, {'storageGib': 249}, {'vmCount': 9}):
            with self.assertRaisesRegex(seed.SeedError, '课程池'):
                seed.routing_reservations(course, {**approval, 'available': {**available, **change}})

    def test_p40_proof_must_match_the_execution_and_immutable_import_after_stop_or_delete(self):
        digest = 'registry.example.org/labweaver/pytorch-cu126@sha256:' + 'f' * 64
        rid, eid = '019640db-5387-7f24-83d4-c0c984192638', '019640db-5387-7f24-83d4-c0c984192639'
        check = {'torch': '2.14.1+cu126', 'cuda': '12.6', 'device': 'Tesla P40', 'capability': [6, 1],
                 'sumOfSquares': 707264, 'matmul': [128, 128]}
        grant = {'imageDigest': digest, 'nodeGroup': 'labs', 'mode': 'exclusive', 'check': check,
                 'resourceId': rid, 'executionId': eid}
        config = {'pytorchP40': {'dev': grant}}
        self.assertIsNone(pytorch_p40(config, 'prod', digest))
        self.assertIsNone(pytorch_p40(config, 'dev', digest[:-1] + '0'))
        invalid = {**grant, 'check': {**check, 'device': 'Tesla V100'}}
        self.assertIsNone(pytorch_p40({'pytorchP40': {'dev': invalid}}, 'dev', digest))
        approved = pytorch_p40(config, 'dev', digest)
        image = {'kind': 'container', 'status': 'ready', 'projectId': 'lab', 'imageId': 'import',
                 'digest': digest, 'source': {'harbor': {'reference': digest}}}
        profile = {'imageId': 'import', 'gpu': {'mode': 'exclusive', 'count': 1}, 'nodeGroup': 'labs'}
        stopped = {'kind': 'container', 'status': 'stopped', 'resourceId': rid, 'projectId': 'lab',
                   'spec': {'profile': profile}}
        deleted = {**stopped, 'status': 'deleted'}
        execution = {'state': 'succeeded', 'resourceId': rid, 'executionId': eid, 'exitCode': 0, 'shell': None,
                     'argv': ['/usr/local/bin/check-pytorch-p40'], 'outputAvailable': True,
                     'stdout': {'truncated': False, 'text': json.dumps(check)}}
        released = {**execution, 'outputAvailable': False}
        self.assertTrue(seed.p40_evidence(approved, [image], stopped, execution))
        self.assertTrue(seed.p40_evidence(approved, [image], {**stopped, 'status': 'ready'}, execution))
        self.assertTrue(seed.p40_evidence(approved, [image], deleted, released))
        # Live containers still require available output; deleted ones require its release marker.
        self.assertFalse(seed.p40_evidence(approved, [image], stopped, released))
        self.assertFalse(seed.p40_evidence(approved, [image], deleted, execution))
        # Deleted history must retain the complete receipt, original spec, identity and grant.
        for change in ({'resourceId': eid}, {'executionId': rid}, {'state': 'failed'}, {'state': 'running'},
                       {'exitCode': 1}, {'exitCode': None}, {'exitCode': False},
                       {'argv': ['echo', json.dumps(check)]}, {'argv': None}, {'shell': 'sh'},
                       {'stdout': {'truncated': False, 'text': ''}},
                       {'stdout': {'truncated': False, 'text': ' '}},
                       {'stdout': {'truncated': False, 'text': json.dumps(check)[:-1]}},
                       {'stdout': {'truncated': True, 'text': json.dumps(check)}},
                       {'stdout': {'truncated': False, 'text': '{}'}},
                       {'stdout': {'text': json.dumps(check)}}, {'stdout': None}):
            self.assertFalse(seed.p40_evidence(approved, [image], deleted, {**released, **change}))
        for change in ({'kind': 'vm'}, {'status': 'ready'}, {'status': 'failed'}, {'status': 'creating'},
                       {'status': 'deleting'}, {'resourceId': eid}, {'projectId': None},
                       {'spec': {}}, {'spec': None}, {'spec': {'profile': {**profile, 'sudo': True}}},
                       {'spec': {'profile': {**profile, 'nodeGroup': 'other'}}},
                       {'spec': {'profile': {**profile, 'gpu': {'mode': 'time_slice', 'count': 1}}}},
                       {'spec': {'profile': {**profile, 'gpu': {'mode': 'exclusive', 'count': 2}}}},
                       {'spec': {'profile': {**profile, 'gpu': None}}}):
            self.assertFalse(seed.p40_evidence(approved, [image], {**deleted, **change}, released))
        for change in ({'projectId': None}, {'projectId': 'other'}, {'digest': 'other'}, {'digest': None},
                       {'status': 'disabled'}, {'kind': 'vm_disk'}, {'imageId': 'other'},
                       {'source': {'builtin': {'name': 'pytorch-cu126'}}},
                       {'source': {'harbor': {'reference': digest[:-1] + '0'}}}, {'source': {}}):
            self.assertFalse(seed.p40_evidence(approved, [{**image, **change}], deleted, released))
        for change in ({'imageDigest': 'other'}, {'nodeGroup': 'other'}, {'mode': 'time_slice'},
                       {'resourceId': eid}, {'executionId': rid}, {'check': {**check, 'device': 'Tesla V100'}},
                       {'check': {}}):
            self.assertFalse(seed.p40_evidence({**approved, **change}, [image], deleted, released))
        self.assertFalse(seed.p40_evidence({}, [image], deleted, released))
        self.assertFalse(seed.p40_evidence(approved, [image], {}, released))
        self.assertFalse(seed.p40_evidence(approved, [image], deleted, {}))
        self.assertFalse(seed.p40_evidence(approved, [], deleted, released))
        self.assertFalse(seed.p40_evidence(approved, [None, {}], deleted, released))
        self.assertFalse(seed.p40_evidence(approved, [image], deleted, released | {'outputAvailable': None}))

    def test_p40_never_selects_a_different_mode_or_a_mixed_gpu_group(self):
        digest = 'registry.example.org/labweaver/pytorch-cu126@sha256:' + 'f' * 64
        image = {'imageId': '019640db-5387-7f24-83d4-c0c984192638', 'digest': digest,
                 'source': {'builtin': {'name': 'pytorch-cu126'}}}
        grant = {'imageDigest': digest, 'nodeGroup': 'labs', 'mode': 'time_slice'}
        gpu = {'model': 'Tesla-P40-SHARED', 'mode': 'time_slice', 'allocatable': 4}
        group = {'name': 'labs', 'gpu': [gpu]}
        self.assertIsNone(seed.pytorch_template(image, None, [group]))
        for changed in ({'name': 'other'}, {'gpu': [{**gpu, 'mode': 'exclusive'}]},
                        {'gpu': [{**gpu, 'model': 'P400'}]}, {'gpu': [gpu, {**gpu, 'model': 'V100'}]},
                        {'gpu': [{**gpu, 'allocatable': 0}]}):
            self.assertIsNone(seed.pytorch_template(image, grant, [{**group, **changed}]))
        template = seed.pytorch_template(image, grant, [group])
        profile = template['resources'][0]['spec']['profile']
        self.assertEqual(profile['gpu'], {'mode': 'time_slice', 'count': 1})
        self.assertEqual(profile['nodeGroup'], 'labs')

    def test_routing_grant_is_stage_and_release_bound_and_errors_do_not_disclose_inputs(self):
        grader = 'registry.example.org/labweaver/grader-templates@sha256:' + 'a' * 64
        grant = {'imageSha256': 'b' * 64, 'templateVersionId': '019640db-5387-7f24-83d4-c0c984192638',
                 'graderDigest': grader}
        source = {'routingSample': {'dev': grant}}
        self.assertIsNone(_routing_sample({}, 'dev', grader))
        self.assertIsNone(_routing_sample(source, 'test', grader))
        self.assertEqual(_routing_sample(source, 'dev', grader)['templateVersionId'], grant['templateVersionId'])
        for change in ({'imageSha256': 'B' * 64}, {'templateVersionId': '00000000-0000-0000-0000-000000000000'},
                       {'graderDigest': grader[:-1] + 'c'}, {'unexpected': 'not allowed'}):
            with self.assertRaises(ValueError) as error:
                _routing_sample({'routingSample': {'dev': {**grant, **change}}}, 'dev', grader)
            for value in [*grant.values(), *change.values()]:
                self.assertNotIn(value, str(error.exception))

    def test_desktop_requires_positive_selftest_and_does_not_charge_memory_twice(self):
        ubuntu = {'imageId': '019640db-5387-7f24-83d4-c0c984192638', 'capabilities': {'sudo': 'ok'},
                  'source': {'builtin': {'name': 'ubuntu-24.04'}}}
        desktop_id = '019640db-5387-7f24-83d4-c0c984192639'

        def specs(capabilities):
            image = {'imageId': desktop_id, 'source': {'builtin': {'name': 'ubuntu-24.04-desktop'}},
                     'capabilities': capabilities}
            with redirect_stderr(StringIO()):
                return [r['spec'] for t in seed.builtin_templates(ubuntu, None, image, None, None, [])
                        for r in t['resources'] if r['spec'].get('desktop')]

        for unsupported in (None, {}, {'desktop': False}, {'desktop': 'true'}):
            self.assertEqual(specs(unsupported), [])
        selected, = specs({'desktop': True, 'sudo': 'ok'})
        self.assertEqual(selected['profile']['imageId'], desktop_id)
        self.assertEqual(selected['profile']['memory'], '2Gi')

    def test_private_namesake_and_later_versions_do_not_replace_the_pinned_platform_version(self):
        body = seed.teaching_template({'imageId': '019640db-5387-7f24-83d4-c0c984192638',
                                       'source': {'builtin': {'name': 'ubuntu-24.04'}}})
        private = {**body, 'id': 'private', 'visibility': 'project', 'ownerId': 'project'}
        older = {**body, 'id': 'original'}
        newer = {**body, 'id': 'extra', 'version': '2'}
        self.assertEqual(seed.installed_templates([private], [body]), {})
        installed = seed.installed_templates([private, newer, older], [body])
        self.assertEqual(installed[body['name']]['id'], 'original')
        for conflicting in ([newer], [{**older, 'resources': []}]):
            with self.assertRaises(seed.SeedError):
                seed.installed_templates(conflicting, [body])

    def test_never_reuse_a_private_or_redirected_billing_project(self):
        body = {'name': 'course', 'description': 'seed marker'}
        pid = '019640db-5387-7f24-83d4-c0c984192638'
        project = {**body, 'id': pid, 'billingProjectId': pid, 'hidden': False, 'organizationId': None}
        for changed in ({'description': 'user content'}, {'billingProjectId': 'other'}, {'hidden': True}):
            with self.assertRaises(seed.SeedError):
                seed.check_project({**project, **changed}, body)

    def test_immutable_release_cannot_silently_change_grader_or_submission_language(self):
        args = ('019640db-5387-7f24-83d4-c0c984192638', 'registry.example.org/grader@sha256:' + 'a' * 64,
                '2028-02-29T14:05:04.003Z')
        cpp = seed.exercise('C++', *args)
        for changed in (seed.exercise('C', *args), {**cpp, 'grader': {**cpp['grader'], 'image': 'untrusted'}}):
            with self.assertRaises(seed.SeedError):
                seed.check_content(changed, cpp, 'exercise')
        self.assertEqual(cpp['dueAt'], '2029-02-28T14:05:04.003Z')

    def test_only_the_current_immutable_lesson_can_satisfy_a_seed(self):
        before = {'grader': {'image': 'grader@sha256:' + 'a' * 64}}
        after = {'grader': {'image': 'grader@sha256:' + 'b' * 64}}
        first = {'experimentId': 'lab', 'version': 1, 'snapshot': before}
        second = {'experimentId': 'lab', 'version': 2, 'snapshot': after}
        self.assertIsNone(seed.installed_release([], 'lab', after, 'C'))
        for versions in ([first, second], [second, first]):
            self.assertIs(seed.installed_release(iter(versions), 'lab', after, 'C'), second)
            with self.assertRaises(seed.SeedError):
                seed.installed_release(versions, 'lab', before, 'C')
            with self.assertRaises(seed.SeedError):
                seed.installed_release(versions, 'other', after, 'C')

    def test_run_both_compilers_and_check_the_example_artifact(self):
        with tempfile.TemporaryDirectory() as work:
            output = subprocess.check_output(['sh', '-c', seed.SUM_TASK], cwd=work, timeout=15)
            self.assertEqual(output, (Path(work) / 'sums.txt').read_bytes())
            self.assertEqual(output.splitlines(), [b'sum-c: -7 + 5 = -2', b'sum-cpp: -7 + 5 = -2'])
            for program in ('sum-c', 'sum-cpp'):
                total = subprocess.check_output(['./' + program], cwd=work, input=b'2147483647 2\n', timeout=2)
                self.assertEqual(total, b'2147483649\n')


if __name__ == '__main__':
    unittest.main()
