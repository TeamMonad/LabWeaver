"""Offline isolation and integrity checks; no cluster or business data."""
from fnmatch import fnmatchcase
import hashlib
import io
from pathlib import Path
import sys
import unittest
import uuid

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent))
import cluster_artifact_backup as archive
import cluster_backup as deployment
import cluster_identity


class ArtifactArchive(unittest.TestCase):
    def setUp(self):
        self.data = bytes(range(256)) * 1025
        self.settings = {'stage': 'test', 'prefix': 'resources/', 'maxBytes': 1 << 30}
        self.artifact = str(uuid.UUID(int=1))
        self.project = str(uuid.UUID(int=2))
        self.other = str(uuid.UUID(int=3))
        self.version = str(uuid.UUID(int=4))
        self.key = 'resources/' + self.artifact
        self.task = 'resources/tasks/' + uuid.UUID(int=5).hex + '/15'
        self.item = {'artifactId': self.artifact, 'projectId': self.project, 'key': self.key,
                     'version': self.version, 'sha256': hashlib.sha256(self.data).hexdigest(),
                     'size': len(self.data), 'expiresAt': '2024-03-14T00:00:00.000Z'}
        self.request = archive.identity(self.item)

    def read(self, request, data=None, stage='test', item=None):
        header = archive.encode({'stage': stage, 'item': item or self.item}) + b'\n'
        source = io.BytesIO(header + (self.data if data is None else data))
        out = io.BytesIO()
        archive.extract(source, out, request, self.settings)
        return out.getvalue()

    def test_archive_outlives_expiry_but_never_backs_up_expired_metadata(self):
        with self.assertRaisesRegex(ValueError, 'expired'):
            archive.validate_item(self.item, self.settings, live=True)
        for key in (self.key, self.task):
            item = dict(self.item, key=key)
            self.assertEqual(self.read(archive.identity(item), item=item), self.data)

    def test_cross_tenant_wrong_version_and_different_key_never_restore(self):
        for change in ({'projectId': self.other}, {'key': self.task}, {'version': self.other}, {'sha256': 'a' * 64}):
            request = dict(self.request, **change)
            self.assertNotEqual(archive.tag('test', self.request), archive.tag('test', request))
            with self.assertRaisesRegex(ValueError, 'cross-project'):
                self.read(request)
        with self.assertRaisesRegex(ValueError, 'cross-project'):
            self.read(self.request, stage='dev')
        with self.assertRaisesRegex(ValueError, 'artifact identity'):
            self.read(self.request, item=dict(self.item, artifactId=self.other))

    def test_corrupt_short_long_and_zero_byte_content(self):
        for data in (self.data[:-1], self.data + b'x', b'x' + self.data[1:]):
            with self.assertRaises(ValueError):
                self.read(self.request, data=data)
        empty = dict(self.item, size=0, sha256=hashlib.sha256(b'').hexdigest())
        self.assertEqual(self.read(archive.identity(empty), data=b'', item=empty), b'')

    def test_unsafe_key_version_and_endpoint_inputs(self):
        for key in ('resources/../' + self.artifact, self.key + '/extra', self.key + '?versionId=x',
                    'resources/staging/' + self.artifact, 'resources/images/' + self.artifact,
                    'https://untrusted.invalid/' + self.key, 'resources/%2e%2e/x', self.task[:-2] + '16',
                    self.task[:-2] + '01', self.task + '/..'):
            with self.assertRaises(ValueError):
                archive.validate_request(dict(self.request, key=key), 'resources/')
        for version in ('null', '', None, 'latest', self.version + '&prefix=other'):
            with self.assertRaises(ValueError):
                archive.validate_request(dict(self.request, version=version), 'resources/')
        for field in archive.KEY_FIELDS:
            with self.assertRaises(ValueError):
                archive.validate_request({k: v for k, v in self.request.items() if k != field}, 'resources/')
        for host in ('attacker.invalid@trusted.invalid', 'trusted.invalid/redirect', 'http://trusted.invalid',
                     '127.0.0.1', 'trusted.invalid:8080', 'trusted.invalid?foo'):
            with self.assertRaises(ValueError):
                archive.oidc_host(host)
        with self.assertRaises(ValueError):
            archive.internal_host('test.svc@other.invalid', 'minio')

    def test_scoped_key_cannot_read_images_staging_or_other_buckets(self):
        policy = deployment.artifact_reader_policy()
        def permits(action, obj, version=self.version):
            return any(s['Effect'] == 'Allow' and action in s['Action']
                       and any(fnmatchcase(version, v) for v in s['Condition']['StringLike']['s3:versionid'])
                       and any(fnmatchcase('arn:aws:s3:::' + obj, r) for r in s['Resource'])
                       for s in policy['Statement'])
        for key in (self.key, self.task, self.task[:-2] + '0'):
            self.assertTrue(permits('s3:GetObjectVersion', 'artifacts/' + key))
            self.assertTrue(permits('s3:GetObject', 'artifacts/' + key))
            self.assertFalse(permits('s3:GetObject', 'artifacts/' + key, ''))
            for forbidden in ('s3:PutObject', 's3:DeleteObjectVersion', 's3:DeleteObject'):
                self.assertFalse(permits(forbidden, 'artifacts/' + key))
        for path in ('backups/' + self.key, 'artifacts/resources/images/' + self.artifact + '/upload',
                     'artifacts/resources/staging/' + self.artifact, 'artifacts/' + self.task[:-2] + '16'):
            self.assertFalse(permits('s3:GetObjectVersion', path))

    def test_client_cannot_acquire_alternate_scope_role_or_audience(self):
        expected = {'clientMappings': {'resource': {'id': 'resource', 'mappings': [{'name': 'invoke'}]}}}
        extra = {'clientMappings': {**expected['clientMappings'],
                                    'supervisor': {'id': 'supervisor', 'mappings': [{'name': 'invoke'}]}}}
        mapper = {'protocolMapper': 'oidc-audience-mapper', 'config': {'included.custom.audience': 'labweaver-resource'}}
        other = dict(mapper, config={'included.custom.audience': 'labweaver-api'})
        for scopes, roles, mappers in ((extra, expected, [mapper]), (expected, extra, [mapper]),
                                       (expected, expected, [mapper, other]),
                                       (dict(expected, realmMappings=[{'name': 'platform_admin'}]), expected, [mapper])):
            with self.assertRaises(ValueError):
                cluster_identity.validate_resource_grants('resource', scopes, roles, mappers)

    def test_restore_cannot_write_repo_or_reach_live_credentials(self):
        pod = deployment.artifact_pod('archive', {'restic': 'restic', 'python': 'python'}, 'isolated')
        volumes = {v['name']: v for v in pod['volumes']}
        self.assertTrue(volumes['repo']['persistentVolumeClaim']['readOnly'])
        self.assertNotEqual(volumes['repo']['persistentVolumeClaim']['claimName'],
                            volumes['output']['persistentVolumeClaim']['claimName'])
        secrets = {v['secret']['secretName'] for v in volumes.values() if 'secret' in v}
        self.assertEqual(secrets, {deployment.ARTIFACT_REPO, 'isolated'})
        self.assertFalse(pod['automountServiceAccountToken'])


if __name__ == '__main__':
    unittest.main()
