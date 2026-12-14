"""Offline Headscale bootstrap checks, using only synthetic key material."""
import base64
import copy
from datetime import datetime, timezone
import hashlib
from pathlib import Path
import sys
import unittest

import jsonpatch
import yaml

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent))
import cluster_headscale_key as keys
from cluster_site import ROOT, Site


def synthetic(index):
    return 'hskey-api-' + 'a-b_c-d_e-f' + str(index) + '-' + hashlib.sha256(bytes([index])).hexdigest()


class HeadscaleAuthority(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.site = Site(yaml.safe_load((ROOT / 'deploy/site.example.yaml').read_text()))

    def test_authority_never_rolls_back_to_a_valid_private_copy(self):
        current, stale = synthetic(1), synthetic(2)
        source = keys.object_for('prod', current)
        source['data'][keys.PREVIOUS] = base64.b64encode(b'opaque rotation state').decode()
        before = copy.deepcopy(source)
        with self.assertRaisesRegex(ValueError, 'dedicated key rejected'):
            keys.select_key(source, 'prod', [stale], {stale}.__contains__, None)
        self.assertIsNone(keys.select_key(source, 'prod', iter([stale]), {current}.__contains__, None))
        self.assertEqual(source, before)
        for change in ({'immutable': True}, {'data': {keys.PREVIOUS: 'eA=='}}, {'data': {keys.KEY: ''}}):
            with self.assertRaises(ValueError):
                keys.select_key(dict(source, **change), 'prod', [stale], {stale}.__contains__, None)
        with self.assertRaises(ValueError):
            keys.select_key(source, 'dev', [stale], {current, stale}.__contains__, None)

    def test_legacy_prefers_valid_service_source_and_never_reissues_on_failure(self):
        service, worker, private = [synthetic(i) for i in (1, 2, 3)]
        choices = [service, worker, private]
        self.assertEqual(keys.select_key(None, 'test', choices, set(choices).__contains__, None), service)
        self.assertEqual(keys.select_key(None, 'test', choices, {worker, private}.__contains__, None), worker)
        with self.assertRaisesRegex(ValueError, 'legacy key'):
            keys.select_key(None, 'test', choices, set().__contains__, self.fail)
        with self.assertRaisesRegex(ValueError, 'before the first full apply'):
            keys.select_key(None, 'test', [], {private}.__contains__, None)

    def test_empty_server_first_install_requires_verification(self):
        self.assertTrue(keys.empty_keyring(b'null\n'))
        self.assertTrue(keys.empty_keyring(b'[]'))
        for raw in (b'[{"id":"1"}]', b'{}', b'false'):
            self.assertFalse(keys.empty_keyring(raw))
        seed = synthetic(1)
        self.assertEqual(keys.select_key(None, 'dev', [], {seed}.__contains__, lambda: seed), seed)
        with self.assertRaisesRegex(ValueError, 'new key not accepted'):
            keys.select_key(None, 'dev', [], set().__contains__, lambda: seed)

    def test_prefix_is_not_split_on_urlsafe_hyphen_and_expiry_is_checked(self):
        value = synthetic(1)
        now = datetime(2031, 4, 1, tzinfo=timezone.utc)
        server = {'prefix': 'hskey-api-a-b_c-d_e-f1-***', 'id': '2', 'expiration': '2031-04-02T00:00:00.123456789Z'}
        self.assertTrue(keys.listed(value, {'apiKeys': [server]}, now))
        self.assertFalse(keys.listed(value, {'apiKeys': [dict(server, expiration='2031-04-01T00:00:00Z')]}, now))
        for rows in ([server, server], [dict(server, prefix='hskey-api-a-***')]):
            with self.assertRaises(ValueError):
                keys.listed(value, {'apiKeys': rows}, now)
        old = 'p-refix.' + hashlib.sha256(b'old').hexdigest()
        self.assertEqual(keys.prefix(old), 'p-refix***')
        for invalid in ('', 'pending-resource-tailnet-loop', value+'\n', value[:-2], 'Bearer '+value):
            with self.assertRaises(ValueError):
                keys.prefix(invalid)

    def test_only_own_resource_sa_may_read_or_patch_one_secret(self):
        role, binding = keys.authority('test')
        self.assertEqual(role['metadata']['namespace'], 'lw-test-vpn')
        self.assertEqual(role['rules'], [{'apiGroups':[''], 'resources':['secrets'],
                                         'resourceNames':['lw-headscale-api-key'], 'verbs':['get','patch']}])
        self.assertEqual(binding['subjects'], [{'kind':'ServiceAccount','namespace':'lw-test','name':'resource-worker'}])
        for field, additions in [('verbs', ['list']), ('verbs', ['update']), ('resourceNames', ['lw-tailnet-router-key'])]:
            changed=copy.deepcopy(role);changed['rules'][0][field].extend(additions)
            with self.assertRaises(ValueError):
                keys.validate_role(changed, role)
        for scope in ({'namespace': 'lw-dev'}, {'name': 'test-runner'}):
            changed=copy.deepcopy(binding);changed['subjects'][0].update(scope)
            with self.assertRaises(ValueError):
                keys.validate_role(changed, binding)

    def test_legacy_configuration_removal_is_cas_and_preserves_other_fields(self):
        access = keys.access(self.site, 'test')
        old = {**access, 'apiKeySecretNamespace': 'lw-test', 'apiKeySecretName': 'resource-service-configuration',
               'headscaleApiKeySecretRef': '/etc/labweaver/headscale-api-key'}
        config = {'stage':'test','workerServiceAccount':'test-runner','access':old}
        obj = {'metadata':{'uid':'first','resourceVersion':'7','name':'verification-configuration'},
               'data':{keys.KEY:base64.b64encode(synthetic(1).encode()).decode(), 'other':'eA==',
                       'config.yaml':base64.b64encode(yaml.safe_dump(config).encode()).decode()}}
        patch = keys.remove_copy_patch(obj,self.site,'test')
        for section,field in [('metadata','uid'), ('metadata','resourceVersion'), ('data',keys.KEY), ('data','config.yaml')]:
            changed=copy.deepcopy(obj);changed[section][field]='changed'
            with self.assertRaises(jsonpatch.JsonPatchTestFailed):
                jsonpatch.apply_patch(changed,patch)
        cleaned=jsonpatch.apply_patch(obj,patch)
        self.assertNotIn(keys.KEY,cleaned['data'])
        self.assertEqual(cleaned['data']['other'],'eA==')
        self.assertEqual(yaml.safe_load(base64.b64decode(cleaned['data']['config.yaml'])),dict(config,access=access))
        self.assertEqual(keys.remove_copy_patch(cleaned,self.site,'test'),[])
        self.assertNotIn('headscaleApiKeySecretRef',access)
        self.assertEqual(access['apiKeySecretNamespace'],'lw-test-vpn')
        self.assertEqual(access['apiKeySecretName'],'lw-headscale-api-key')
        for hazard in ({'headscaleApi':'https://other.invalid/api/v1/'}, {'vpnNamespace':'lw-prod-vpn'}):
            with self.assertRaises(ValueError):
                keys.configure_external(dict(config,access=dict(old,**hazard)),self.site,'test','full')

    def test_wrong_pod_owner_or_tls_service_cannot_receive_credentials(self):
        meta={'namespace':'lw-dev-vpn','name':'headscale','labels':{keys.STAGE:'dev','app':'headscale'}}
        deployment={'metadata':dict(meta,uid='deployment')}
        service={'metadata':meta,'spec':{'selector':{'app':'headscale'},'ports':[{'port':8443,'targetPort':8443}]}}
        rs={'metadata':{'uid':'rs','ownerReferences':[{'controller':True,'uid':'deployment'}]}}
        pod={'metadata':dict(meta,name='headscale-pod',ownerReferences=[{'controller':True,'uid':'rs'}]),
             'status':{'phase':'Running'},'spec':{'containers':[{'name':'headscale','image':'locked'}],
             'volumes':[{'name':'tls','secret':{'secretName':'headscale-public-tls'}}]}}
        def selected(svc, replicas, pods):
            return keys.checked_pod('dev',self.site,'locked',deployment,svc,replicas,pods)
        self.assertEqual(selected(service,[rs],[pod]),'headscale-pod')
        wrong_image=copy.deepcopy(pod);wrong_image['spec']['containers'][0]['image']='foreign'
        other=copy.deepcopy(service);other['metadata']['namespace']='lw-prod-vpn'
        for args in [(service,[],[pod]), (other,[rs],[pod]), (service,[rs],[wrong_image]), (service,[rs],[pod,pod])]:
            with self.assertRaises(ValueError):
                selected(*args)


if __name__=='__main__':
    unittest.main()
