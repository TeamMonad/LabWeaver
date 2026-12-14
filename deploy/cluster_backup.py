"""M12 platform backup infrastructure (delivery plan 4.4).

The lw-backup namespace holds the platform's own encrypted restic repository:
a local-path volume pinned to the deployment-input backup node, the daily
full-backup CronJob (seven daily generations kept) and - only when the offsite
deployment inputs exist - the offsite copy CronJob. The daily job mounts the
NFS data share read-only, so every VM/network volume on lw-nfs-data is in the
same encrypted snapshot.
Business artifacts are not files on this share. Each stage has a separate
encrypted local-path repository, a version-only MinIO principal and a
Resource metadata client. Restore Jobs mount neither source credential.
Database backups stay with CNPG/Barman (the high_availability pins in
deploy/versions.lock.yml); this module never touches a CNPG cluster. Sandbox
workspaces are never backed up (their TTL is at most 24h); the per-project
backup CronJobs are created at runtime by the Resource worker from the same
locked restic image.

The Headscale SQLite database lives on the control-plane node's local-path
volume and is copied consistently with SQLite's online backup API before restic
uploads it to the stage object store. That CronJob is created by the `vpn`
action through :func:`headscale_backup`, because it depends on the VPN
namespace and PVC that action owns.
"""
import base64
import json
import os
from pathlib import Path
import re
import secrets
import subprocess
import tempfile
import urllib.parse
import uuid

import cluster_artifact_backup as artifacts
from cluster_site import ARTIFACT_STORE, BACKUP_STORE


def test_session(prefix, *, create=False):
    """Mint a 15-minute single-repository session in the short-lived init container.

    Only a new per-volume backup can request writes. Restic can remove locks,
    but cannot delete any snapshot, index or pack.
    """
    if not re.fullmatch(r'projects/[0-9a-f]{32}/[0-9a-f]{32}', prefix) and (prefix != 'headscale/test' or create):
        raise ValueError('invalid test repository prefix')
    return f'prefix = {prefix!r}\ncreate = {create!r}\n' + r'''
import datetime, hashlib, hmac, http.client, json, os, shlex, ssl, sys, urllib.parse, xml.etree.ElementTree as ET
sys.excepthook = lambda *args: print('STS exchange failed', file=sys.stderr)
os.umask(0o077)
host = 'minio.lw-test.svc'
bucket = 'arn:aws:s3:::' + os.environ['BUCKET']
objects = bucket + '/' + prefix + '/'
actions = ['s3:GetObject']
policy = {'Version':'2012-10-17','Statement':[
 {'Effect':'Allow','Action':['s3:GetBucketLocation'],'Resource':[bucket]},
 {'Effect':'Allow','Action':['s3:ListBucket'],'Resource':[bucket], 'Condition':{'StringLike':{'s3:prefix':[prefix+'/*']}}},
 {'Effect':'Allow','Action':actions,'Resource':[objects + '*']}]}
if create:
    actions.extend(['s3:PutObject','s3:AbortMultipartUpload','s3:ListMultipartUploadParts'])
    policy['Statement'].append({'Effect':'Allow','Action':['s3:DeleteObject'],'Resource':[objects+'locks/*']})
body = urllib.parse.urlencode({'Action':'AssumeRole','Version':'2011-06-15','DurationSeconds':'900','Policy':json.dumps(policy)}).encode()
now = datetime.datetime.now(datetime.timezone.utc).strftime('%Y%m%dT%H%M%SZ')
scope = now[:8] + '/us-east-1/sts/aws4_request'
digest = hashlib.sha256(body).hexdigest()
headers = {'content-type':'application/x-www-form-urlencoded','host':host+':9000','x-amz-content-sha256':digest,'x-amz-date':now}
signed = ';'.join(headers)
canonical = 'POST\n/\n\n' + ''.join(k+':'+v+'\n' for k,v in headers.items()) + '\n' + signed + '\n' + digest
key = ('AWS4'+os.environ['SECRET']).encode()
for part in scope.split('/'):
    key = hmac.digest(key, part.encode(), 'sha256')
signature = hmac.digest(key, ('AWS4-HMAC-SHA256\n' + now+'\n'+scope+'\n'+hashlib.sha256(canonical.encode()).hexdigest()).encode(), 'sha256').hex()
headers['authorization'] = 'AWS4-HMAC-SHA256 Credential='+os.environ['ACCESS']+'/'+scope+', SignedHeaders='+signed+', Signature='+signature
conn = http.client.HTTPSConnection(host,9000,timeout=15,context=ssl.create_default_context(cafile='/ca/ca.crt'))
conn.request('POST','/',body,headers)
response = conn.getresponse()
if response.status!=200:
    raise SystemExit('STS HTTP '+str(response.status))
result = ET.fromstring(response.read(65536))
with open('/session/env','x') as stream:
    for var,field in [('AWS_ACCESS_KEY_ID','AccessKeyId'),('AWS_SECRET_ACCESS_KEY','SecretAccessKey'),('AWS_SESSION_TOKEN','SessionToken')]:
        value = result.findtext('.//{*}'+field)
        if not value: raise SystemExit('missing session attribute')
        stream.write('export '+var+'='+shlex.quote(value)+'\n')
'''


RESTIC_SCRIPT = '\n'.join((
    'set -eu',
    'mkdir -p /repo',
    # Initialize once; later runs back up the NFS data share.
    'restic snapshots --no-lock >/dev/null 2>&1 || restic init',
    'restic backup /nfs-data --tag scope=platform --host lw-backup',
    'restic forget --group-by paths,tags --keep-daily 7 --prune',
))

OFFSITE_SCRIPT = '\n'.join((
    'set -eu',
    # restic copy reads --from-repo and writes --repo, not the reverse.
    'export RESTIC_FROM_REPOSITORY="$RESTIC_REPOSITORY" RESTIC_FROM_PASSWORD="$RESTIC_PASSWORD"',
    'export RESTIC_REPOSITORY="s3:https://${OFFSITE_ENDPOINT}/${OFFSITE_BUCKET}/platform"',
    'restic snapshots --no-lock >/dev/null 2>&1 || restic init --from-repo "$RESTIC_FROM_REPOSITORY" --copy-chunker-params',
    'restic copy',
))

# Shared by the isolated backup/inspection containers (including Python 3.10).
HASH_FILE = """
import hashlib
buffer = memoryview(bytearray(256 * 1024))
def file_digest(path):
    digest = hashlib.sha256()
    with open(path, 'rb') as stream:
        while size := stream.readinto(buffer):
            digest.update(buffer[:size])
    return digest
"""

# SQLite reads the active WAL via the live read-only mount. Never open the
# source in create mode or copy a live database, socket or stale WAL/SHM.
HEADSCALE_SQLITE_SCRIPT = """set -eu
umask 077
python3 -I - <<'PY'
""" + HASH_FILE + """
import json, pathlib, shutil, sqlite3
source = sqlite3.connect('file:/hs/db.sqlite?mode=ro', uri=True)
target = sqlite3.connect('/backup/db.sqlite')
source.backup(target)
source.close()
target.execute('PRAGMA journal_mode=DELETE')
if target.execute('PRAGMA integrity_check').fetchall() != [('ok',)]:
    raise RuntimeError('invalid Headscale database')
target.close()
for name in ('noise_private.key', 'derp_server_private.key'):
    shutil.copyfile('/hs/' + name, '/backup/' + name)
manifest = {}
for path in pathlib.Path('/backup').iterdir():
    if not path.is_file() or not path.stat().st_size:
        raise RuntimeError('missing Headscale state')
    manifest[path.name] = file_digest(path).hexdigest()
pathlib.Path('/backup/manifest.json').write_text(json.dumps(manifest))
PY"""

HEADSCALE_RESTIC_SCRIPT = '\n'.join((
    'set -eu',
    'restic snapshots --no-lock >/dev/null 2>&1 || restic init',
    'restic backup /backup --tag scope=headscale --host headscale',
    'restic forget --group-by paths,tags --keep-daily 7 --prune',
))

NFS_SHARE_PATH = '/var/lib/labweaver/data/nfs'

ARTIFACT_JOB = 'lw-backup-artifacts'
ARTIFACT_REPO = ARTIFACT_JOB + '-repo'
ARTIFACT_SOURCE = ARTIFACT_JOB + '-source'
ARTIFACT_CLIENT = ARTIFACT_JOB + '-client'


def artifact_reader_policy():
    # The pinned MinIO checks GetObject even on GET ?versionId=. Require
    # s3:versionid on both actions; never authorize a read of implicit latest.
    base = 'arn:aws:s3:::' + ARTIFACT_STORE['bucket'] + '/' + ARTIFACT_STORE['objectPrefix']
    task = base + 'tasks/' + '?' * 32 + '/'
    version = '????????-????-????-????-????????????'
    return {'Version': '2012-10-17', 'Statement': [{
        'Effect': 'Allow', 'Action': ['s3:GetObject', 's3:GetObjectVersion'],
        'Condition': {'StringLike': {'s3:versionid': [version]}},
        'Resource': [base + version, *(task + str(index) for index in range(16))],
    }]}


def configure_minio(client, stage, port, ca, account, private, credentials, save, get, secret, scoped_account):
    """Keep existing runtime credentials intact. New keys are server-generated
    under inline policies, never provisioned by putting a secret in mc argv."""
    ns = 'lw-' + stage
    host = artifacts.internal_host(stage, 'minio') + ':' + str(port)
    bucket, backup_bucket = ARTIFACT_STORE['bucket'], BACKUP_STORE['bucket']
    with tempfile.TemporaryDirectory(dir=private) as directory:
        certs = Path(directory) / 'certs/CAs'
        certs.mkdir(parents=True)
        (certs / 'stage.crt').write_text(ca)

        def mc(*args, runtime=False):
            access, password = ((account['s3Access'], account['s3Secret']) if runtime
                                else ('lw-root', account['minioRoot']))
            userinfo = ':'.join(urllib.parse.quote(part, safe='') for part in (access, password))
            # Avoid cached aliases, debug logging and bootstrap diagnostics
            # containing raw stdout/stderr (an access-key response is secret).
            result = subprocess.run([str(client), '--config-dir', directory, '--resolve', host + '=127.0.0.1', *args],
                                    env={'HOME': directory, 'PATH': os.environ['PATH'], 'NO_PROXY': '*',
                                         'MC_HOST_stage': 'https://' + userinfo + '@' + host}, capture_output=True)
            if result.returncode:
                raise RuntimeError('stage object store administration failed during ' + args[0])
            return result.stdout

        for name in (bucket, backup_bucket):
            mc('mb', '--ignore-existing', 'stage/' + name)
        mc('version', 'enable', 'stage/' + bucket)
        if 's3Access' not in account or 's3Secret' not in account:
            if 's3Access' in account or 's3Secret' in account or get('secret', 'lw-artifact-store', ns):
                raise ValueError('recover the original stage object store credentials before bootstrap')
            policy = {'Version': '2012-10-17', 'Statement': []}
            for name in (bucket, backup_bucket):
                arn = 'arn:aws:s3:::' + name
                policy['Statement'].extend([
                    {'Effect': 'Allow', 'Action': ['s3:ListBucket', 's3:GetBucketLocation'], 'Resource': [arn]},
                    {'Effect': 'Allow', 'Action': ['s3:GetObject', 's3:PutObject', 's3:DeleteObject'],
                     'Resource': [arn + '/*']},
                ])
            runtime = scoped_account(mc, 'stage', ns + '-object-runtime', policy, credentials, save, private)
            account.update(s3Access=runtime['access-key'], s3Secret=runtime['secret-key'])
            save(private / ('v3-' + stage + '.json'), account)
        for name in (bucket, backup_bucket):
            mc('stat', 'stage/' + name, runtime=True)

        name = ns + '-artifact-reader'
        if not (private / (name + '.json')).exists() and get('secret', ARTIFACT_SOURCE, ns):
            raise ValueError('recover the protected artifact reader file before bootstrap')
        source = scoped_account(mc, 'stage', name, artifact_reader_policy(), credentials, save, private)
        secret(ARTIFACT_SOURCE, ns, {**source, 'ca.crt': ca})


def artifact_storage(stage, config, site, get):
    # The source is the NFS-backed MinIO volume. Pin the independent local
    # repository off that disk and never silently move or resize a bound PVC.
    preferred = site.node(config['backupNodeAddress'])['name'] if config.get('backupNodeAddress') else None
    sources = {node['name'] for node in site.role('data-disk')}
    candidates = [node['name'] for node in site.workers if node['name'] not in sources]
    if not candidates:
        raise ValueError('artifact backup requires a worker independent of the NFS data node')
    node = preferred if preferred in candidates else candidates[0]
    size = config.get('artifactBackupStorageGiB', {}).get(stage, 32)
    if type(size) is not int or size < 1:
        raise ValueError('artifactBackupStorageGiB must map stages to positive integer GiB')
    repo = get('pvc', ARTIFACT_REPO, 'lw-' + stage)
    if repo:
        selected = repo['metadata'].get('annotations', {}).get('volume.kubernetes.io/selected-node')
        if (repo['spec']['storageClassName'] != 'local-path' or (selected and selected != node)
                or (repo['spec'].get('volumeName') and not selected)
                or repo['spec']['resources']['requests']['storage'] != f'{size}Gi'):
            raise ValueError('existing artifact archive placement differs')
    return node, size, repo


def artifact_pod(node, images, restore=None):
    restoring = restore is not None
    volumes = [{'name': 'repo', 'persistentVolumeClaim': {'claimName': ARTIFACT_REPO, 'readOnly': restoring}},
               {'name': 'worker', 'configMap': {'name': ARTIFACT_JOB}},
               {'name': 'tools', 'emptyDir': {}}, {'name': 'tmp', 'emptyDir': {}}]
    mounts = [{'name': 'repo', 'mountPath': '/repo', 'readOnly': restoring},
              {'name': 'worker', 'mountPath': '/worker', 'readOnly': True},
              {'name': 'tools', 'mountPath': '/tools', 'readOnly': True},
              {'name': 'tmp', 'mountPath': '/tmp'}]

    def mount_secret(name, secret_name):
        volumes.append({'name': name, 'secret': {'secretName': secret_name, 'defaultMode': 0o440}})
        mounts.append({'name': name, 'mountPath': '/run/' + name, 'readOnly': True})

    mount_secret('repository', ARTIFACT_REPO)
    if restoring:
        mount_secret('request', restore)
        volumes.append({'name': 'output', 'persistentVolumeClaim': {'claimName': restore}})
        mounts.append({'name': 'output', 'mountPath': '/restore'})
    else:
        mount_secret('client', ARTIFACT_CLIENT)
        mount_secret('source', ARTIFACT_SOURCE)
    security = {'capabilities': {'drop': ['ALL']}, 'allowPrivilegeEscalation': False, 'readOnlyRootFilesystem': True}
    resources = {'requests': {'cpu': '100m', 'memory': '128Mi', 'ephemeral-storage': '128Mi'},
                 'limits': {'cpu': '1', 'memory': '1Gi', 'ephemeral-storage': '1Gi'}}
    return {
        'nodeSelector': {'kubernetes.io/hostname': node}, 'restartPolicy': 'Never',
        'automountServiceAccountToken': False, 'enableServiceLinks': False,
        'imagePullSecrets': [{'name': 'harbor-pull'}],
        'securityContext': {'runAsNonRoot': True, 'runAsUser': 65532, 'runAsGroup': 65532, 'fsGroup': 65532,
                            'seccompProfile': {'type': 'RuntimeDefault'}},
        'volumes': volumes,
        'initContainers': [{'name': 'restic', 'image': images['restic'], 'securityContext': security,
                            'command': ['sh', '-ec', 'cp \"$(command -v restic)\" /tools/restic'],
                            'volumeMounts': [{'name': 'tools', 'mountPath': '/tools'}], 'resources': resources}],
        'containers': [{'name': 'artifacts', 'image': images['python'], 'securityContext': security,
                        'resources': resources, 'volumeMounts': mounts,
                        'command': ['python3', '-I', '-B', '/worker/worker.py', 'restore' if restoring else 'backup'],
                        'env': [{'name': 'RESTIC_PASSWORD_FILE', 'value': '/run/repository/password'},
                                {'name': 'RESTIC_REPOSITORY', 'value': 'local:/repo'},
                                {'name': 'RESTIC_CACHE_DIR', 'value': '/tmp/cache'},
                                {'name': 'HOME', 'value': '/tmp'}]}],
    }


def artifact_images(lock, registry, manifest):
    images = lock['platform_container_images']
    runtime = images['pi_base']
    if manifest.is_file():
        migration = json.loads(manifest.read_text())['images'].get('migration')
        if migration:
            if not re.fullmatch(re.escape(registry) + r'/labweaver/migration@sha256:[0-9a-f]{64}', migration):
                raise ValueError('untrusted artifact backup image')
            runtime = migration
    return {'python': runtime, 'restic': images['restic']}


def artifact_backup(apply, secret, credentials, private, stage, config, site, images, get, client_secret):
    ns = 'lw-' + stage
    node, size, repo = artifact_storage(stage, config, site, get)
    password_name = ns + '-artifact-restic'
    if not (private / (password_name + '.json')).exists() and (repo or get('secret', ARTIFACT_REPO, ns)):
        raise ValueError('recover the original artifact repository password before bootstrap')
    password = credentials(password_name, lambda: {'password': secrets.token_urlsafe(32)})
    secret(ARTIFACT_REPO, ns, password)
    secret(ARTIFACT_CLIENT, ns, {'secret': client_secret, 'host': artifacts.oidc_host(site.keycloak)})
    labels = {'app': ARTIFACT_JOB, 'labweaver.io/stage': stage}
    meta = {'namespace': ns, 'name': ARTIFACT_JOB, 'labels': labels}
    apply({'apiVersion': 'v1', 'kind': 'PersistentVolumeClaim', 'metadata': {**meta, 'name': ARTIFACT_REPO},
           'spec': {'accessModes': ['ReadWriteOnce'], 'storageClassName': 'local-path',
                    'resources': {'requests': {'storage': f'{size}Gi'}}}})
    settings = {'stage': stage, 'prefix': ARTIFACT_STORE['objectPrefix'], 'bucket': ARTIFACT_STORE['bucket'],
                'maxBytes': ARTIFACT_STORE['maxObjectBytes']}
    apply({'apiVersion': 'v1', 'kind': 'ConfigMap', 'metadata': meta,
           'data': {'worker.py': Path(artifacts.__file__).read_text(), 'settings.json': json.dumps(settings)}})
    apply({'apiVersion': 'networking.k8s.io/v1', 'kind': 'NetworkPolicy', 'metadata': meta,
           'spec': {'podSelector': {'matchLabels': {'app': 'resource-service'}}, 'policyTypes': ['Ingress'],
                    'ingress': [{'from': [{'podSelector': {'matchLabels': labels}}],
                                 'ports': [{'protocol': 'TCP', 'port': 8443}]}]}})
    apply({'apiVersion': 'batch/v1', 'kind': 'CronJob', 'metadata': meta, 'spec': {
        'schedule': '27 2 * * *', 'concurrencyPolicy': 'Forbid', 'successfulJobsHistoryLimit': 2,
        'failedJobsHistoryLimit': 3, 'jobTemplate': {'spec': {'backoffLimit': 1, 'activeDeadlineSeconds': 14400,
            'template': {'metadata': {'labels': labels}, 'spec': artifact_pod(node, images)}}}}})


def restore_artifact(stage, request_file, config, site, images, get, kubectl):
    """Create an isolated, create-only output PVC. No source object or DB writes."""
    request = artifacts.validate_request(json.loads(request_file.read_bytes()), ARTIFACT_STORE['objectPrefix'])
    ns = 'lw-' + stage
    node, size, repo = artifact_storage(stage, config, site, get)
    if (not repo or repo['status']['phase'] != 'Bound'
            or repo['metadata'].get('annotations', {}).get('labweaver.io/managed-by') != 'v3-bootstrap'
            or repo['metadata']['labels'].get('labweaver.io/stage') != stage):
        raise ValueError('managed stage artifact archive not available')
    cm = get('configmap', ARTIFACT_JOB, ns)
    if (not cm or cm['metadata'].get('annotations', {}).get('labweaver.io/managed-by') != 'v3-bootstrap'
            or cm['data']['worker.py'] != Path(artifacts.__file__).read_text()
            or json.loads(cm['data']['settings.json'])['stage'] != stage):
        raise ValueError('artifact restore worker differs from stage bootstrap')
    name = 'lw-artifact-restore-' + uuid.uuid4().hex[:20]
    labels = {'app': 'lw-artifact-restore', 'labweaver.io/stage': stage, 'labweaver.io/project-id': request['projectId']}
    meta = {'namespace': ns, 'name': name, 'labels': labels}

    def create(obj):
        return json.loads(kubectl('-n', ns, 'create', '-f', '-', '-o', 'json', data=json.dumps(obj).encode()))

    pvc = create({'apiVersion': 'v1', 'kind': 'PersistentVolumeClaim', 'metadata': meta,
                  'spec': {'storageClassName': 'local-path', 'accessModes': ['ReadWriteOnce'],
                           'resources': {'requests': {'storage': f'{size}Gi'}}}})
    uid = pvc['metadata']['uid']
    print('Isolated artifact output PVC ' + ns + '/' + name + ' uid=' + uid, flush=True)
    owned = {**meta, 'ownerReferences': [{'apiVersion': 'v1', 'kind': 'PersistentVolumeClaim', 'name': name, 'uid': uid}]}
    create({'apiVersion': 'v1', 'kind': 'Secret', 'metadata': owned, 'immutable': True,
            'stringData': {'request.json': json.dumps(request)}})
    create({'apiVersion': 'networking.k8s.io/v1', 'kind': 'NetworkPolicy', 'metadata': owned,
            'spec': {'podSelector': {'matchLabels': labels}, 'policyTypes': ['Egress'], 'egress': []}})
    job = create({'apiVersion': 'batch/v1', 'kind': 'Job', 'metadata': owned,
                  'spec': {'backoffLimit': 0, 'activeDeadlineSeconds': 3600,
                           'template': {'metadata': {'labels': labels}, 'spec': artifact_pod(node, images, name)}}})
    kubectl('-n', ns, 'wait', 'job/' + name, '--for=condition=complete', '--timeout=61m')
    if get('job', name, ns)['metadata']['uid'] != job['metadata']['uid'] or get('pvc', name, ns)['metadata']['uid'] != uid:
        raise ValueError('artifact recovery object replaced')
    result = json.loads(kubectl('-n', ns, 'logs', 'job/' + name, '-c', 'artifacts'))
    if result['sha256'] != request['sha256'] or not re.fullmatch('[0-9a-f]{64}', result['snapshot']):
        raise ValueError('unverified artifact recovery receipt')
    print('Isolated /artifact verified; snapshot=' + result['snapshot'] + ' sha256=' + result['sha256'])


def backup(apply, namespace, secret, credentials, lock, config, site, private_file):
    restic = lock['platform_container_images']['restic']
    address = config.get('backupNodeAddress')
    if not address:
        raise ValueError('backupNodeAddress (the node whose local-path disk holds the backup repository) is required')
    node = site.node(address)
    data_nodes = site.role('data-disk')
    if len(data_nodes) != 1:
        raise ValueError('exactly one data-disk node is required to back up the lw-nfs-data share')
    data_node = data_nodes[0]
    password = credentials('backup-restic', lambda: {'password': secrets.token_urlsafe(32)})
    namespace('lw-backup')
    # local-path binds on first use; the CronJob nodeSelector pins the volume
    # to the deployment-input backup node.
    apply({'apiVersion': 'v1', 'kind': 'PersistentVolumeClaim', 'metadata': {'name': 'backup-repo', 'namespace': 'lw-backup'}, 'spec': {'accessModes': ['ReadWriteOnce'], 'storageClassName': 'local-path', 'resources': {'requests': {'storage': str(config.get('backupStorage', '100Gi'))}}}})
    # The repository password stays an independent Secret; no CronJob carries
    # credentials inline.
    secret('lw-backup-restic', 'lw-backup', {'password': password['password']})

    def cronjob(name, schedule, script, env, volumes=(), mounts=()):
        return {'apiVersion': 'batch/v1', 'kind': 'CronJob', 'metadata': {'name': name, 'namespace': 'lw-backup', 'labels': {'app': 'lw-backup', 'app.kubernetes.io/part-of': 'labweaver-infrastructure'}}, 'spec': {'schedule': schedule, 'concurrencyPolicy': 'Forbid', 'successfulJobsHistoryLimit': 3, 'failedJobsHistoryLimit': 3, 'jobTemplate': {'spec': {'template': {'metadata': {'labels': {'app': 'lw-backup'}}, 'spec': {'nodeSelector': {'kubernetes.io/hostname': node['name']}, 'restartPolicy': 'Never', 'automountServiceAccountToken': False, # The NFS share carries files of every runtime uid (VM disks, CSI roots);
        # root without capabilities is the only identity that can read them. The
        # lw-backup namespace is platform-owned and enforces baseline PSA.
        'securityContext': {'runAsUser': 0, 'runAsGroup': 0, 'seccompProfile': {'type': 'RuntimeDefault'}}, 'containers': [{'name': 'restic', 'image': restic, 'command': ['sh', '-c', script], 'env': env, 'volumeMounts': [{'name': 'backup-repo', 'mountPath': '/repo'}, *mounts], 'resources': {'requests': {'cpu': '100m', 'memory': '256Mi'}, 'limits': {'cpu': '2', 'memory': '2Gi'}}, 'securityContext': {'allowPrivilegeEscalation': False, 'capabilities': {'drop': ['ALL'], 'add': ['DAC_OVERRIDE']}}}], 'volumes': [{'name': 'backup-repo', 'persistentVolumeClaim': {'claimName': 'backup-repo'}}, *volumes]}}}}}}

    apply(cronjob('lw-backup-daily', '17 3 * * *', RESTIC_SCRIPT, [
        {'name': 'RESTIC_REPOSITORY', 'value': 'local:/repo'},
        {'name': 'RESTIC_PASSWORD', 'valueFrom': {'secretKeyRef': {'name': 'lw-backup-restic', 'key': 'password'}}},
    ], [{'name': 'nfs-data', 'nfs': {'server': data_node['address'], 'path': NFS_SHARE_PATH, 'readOnly': True}}], [{'name': 'nfs-data', 'mountPath': '/nfs-data', 'readOnly': True}]))
    # The offsite copy exists only when both deployment inputs are present;
    # its credentials are a third independent Secret (the secret key follows
    # the repository convention of a protected 0600 file outside Git). Without
    # them the platform keeps same-site backups only, which the delivery
    # report states explicitly.
    endpoint = str(config.get('offsite_s3_endpoint') or '').strip()
    bucket = str(config.get('offsite_s3_bucket') or '').strip()
    if bool(endpoint) != bool(bucket):
        raise ValueError('offsite_s3_endpoint and offsite_s3_bucket must be provided together')
    if not endpoint:
        return
    access_key = str(config.get('offsite_s3_access_key') or '').strip()
    secret_key_file = config.get('offsite_s3_secret_key_file')
    if not access_key or not secret_key_file:
        raise ValueError('offsite_s3_access_key and offsite_s3_secret_key_file are required with the offsite S3 inputs')
    secret_key = private_file(secret_key_file).read_text().strip()
    secret('lw-backup-offsite', 'lw-backup', {'endpoint': endpoint, 'bucket': bucket, 'access-key': access_key, 'secret-key': secret_key})
    apply(cronjob('lw-backup-offsite', '43 4 * * *', OFFSITE_SCRIPT, [
        {'name': 'RESTIC_REPOSITORY', 'value': 'local:/repo'},
        {'name': 'RESTIC_PASSWORD', 'valueFrom': {'secretKeyRef': {'name': 'lw-backup-restic', 'key': 'password'}}},
        {'name': 'OFFSITE_ENDPOINT', 'valueFrom': {'secretKeyRef': {'name': 'lw-backup-offsite', 'key': 'endpoint'}}},
        {'name': 'OFFSITE_BUCKET', 'valueFrom': {'secretKeyRef': {'name': 'lw-backup-offsite', 'key': 'bucket'}}},
        {'name': 'AWS_ACCESS_KEY_ID', 'valueFrom': {'secretKeyRef': {'name': 'lw-backup-offsite', 'key': 'access-key'}}},
        {'name': 'AWS_SECRET_ACCESS_KEY', 'valueFrom': {'secretKeyRef': {'name': 'lw-backup-offsite', 'key': 'secret-key'}}},
    ]))


def headscale_backup(apply, secret, stage_namespace, restic_password, get, cronjob):
    """Pins one daily consistent SQLite backup of the VPN namespace to the
    control-plane node and uploads it to the stage object store.

    The pod lives in the vpn namespace (the only place the headscale PVC can be
    mounted) and its images are allowed there through the backup-label branch of
    the namespace image fence. MinIO ingress is opened for exactly this
    namespace.
    """
    vpn_namespace = cronjob['metadata']['namespace']
    labels = cronjob['metadata']['labels']
    stage_ca = get('secret', 'stage-ca', stage_namespace)
    artifact = get('secret', 'lw-artifact-store', stage_namespace)
    if not stage_ca or not artifact:
        raise ValueError('the stage CA and object store secret must exist before the VPN backup is created')
    ca_pem = base64.b64decode(stage_ca['data']['tls.crt']).decode()
    access_key = base64.b64decode(artifact['data']['access-key']).decode()
    secret_key = base64.b64decode(artifact['data']['secret-key']).decode()
    secret('lw-headscale-backup', vpn_namespace, {
        'password': restic_password,
        'access-key': access_key,
        'secret-key': secret_key,
        'ca.crt': ca_pem,
    })
    # NetworkPolicies are additive; the chart's stage-services policy only
    # admits the stage namespace and lw-ingress, so the VPN namespace needs its
    # own allowance for the object store.
    apply({'apiVersion': 'networking.k8s.io/v1', 'kind': 'NetworkPolicy', 'metadata': {'name': 'headscale-backup-to-minio', 'namespace': stage_namespace, 'labels': labels}, 'spec': {'podSelector': {'matchLabels': {'app': 'minio'}}, 'policyTypes': ['Ingress'], 'ingress': [{'from': [{'namespaceSelector': {'matchLabels': {'kubernetes.io/metadata.name': vpn_namespace}}}], 'ports': [{'port': 9000, 'protocol': 'TCP'}]}]}})
    apply(cronjob)


def headscale_cronjob(stage, control_node, restic, sqlite_image):
    stage_namespace = 'lw-' + stage
    vpn_namespace = stage_namespace + '-vpn'
    repository = 's3:https://minio.' + stage_namespace + '.svc:9000/' + BACKUP_STORE['bucket'] + '/headscale/' + stage
    labels = {'app.kubernetes.io/part-of': 'labweaver-infrastructure', 'labweaver.io/stage': stage, 'app': 'lw-headscale-backup'}
    return {'apiVersion': 'batch/v1', 'kind': 'CronJob', 'metadata': {'name': 'headscale-backup', 'namespace': vpn_namespace, 'labels': labels}, 'spec': {'schedule': '53 3 * * *', 'concurrencyPolicy': 'Forbid', 'successfulJobsHistoryLimit': 1, 'failedJobsHistoryLimit': 1, 'jobTemplate': {'spec': {'backoffLimit': 1, 'activeDeadlineSeconds': 1800, 'ttlSecondsAfterFinished': 86400, 'template': {'metadata': {'labels': {**labels, 'labweaver.io/backup': 'true'}}, 'spec': {
        'nodeSelector': {'kubernetes.io/hostname': control_node},
        'imagePullSecrets': [{'name': 'harbor-pull'}],
        'tolerations': [{'key': 'node-role.kubernetes.io/control-plane', 'operator': 'Exists', 'effect': 'NoSchedule'}],
        'restartPolicy': 'Never',
        'automountServiceAccountToken': False,
        'priorityClassName': 'lw-user',
        'securityContext': {'runAsUser': 0, 'runAsGroup': 0, 'seccompProfile': {'type': 'RuntimeDefault'}},
        'initContainers': [{'name': 'sqlite-backup', 'image': sqlite_image, 'command': ['sh', '-c', HEADSCALE_SQLITE_SCRIPT], 'env': [{'name': 'PYTHONDONTWRITEBYTECODE', 'value': '1'}],
            'securityContext': {'allowPrivilegeEscalation': False, 'readOnlyRootFilesystem': True, 'capabilities': {'drop': ['ALL']}},
            'resources': {'requests': {'cpu': '100m', 'memory': '128Mi'}, 'limits': {'cpu': '500m', 'memory': '512Mi'}},
            'volumeMounts': [{'name': 'data', 'mountPath': '/hs', 'readOnly': True}, {'name': 'backup', 'mountPath': '/backup'}]}],
        'containers': [{'name': 'restic', 'image': restic, 'command': ['sh', '-c', HEADSCALE_RESTIC_SCRIPT],
            'env': [{'name': 'RESTIC_REPOSITORY', 'value': repository}, {'name': 'RESTIC_PASSWORD', 'valueFrom': {'secretKeyRef': {'name': 'lw-headscale-backup', 'key': 'password'}}},
                {'name': 'AWS_ACCESS_KEY_ID', 'valueFrom': {'secretKeyRef': {'name': 'lw-headscale-backup', 'key': 'access-key'}}},
                {'name': 'AWS_SECRET_ACCESS_KEY', 'valueFrom': {'secretKeyRef': {'name': 'lw-headscale-backup', 'key': 'secret-key'}}},
                {'name': 'SSL_CERT_FILE', 'value': '/etc/labweaver/ca.crt'}, {'name': 'AWS_DEFAULT_REGION', 'value': 'us-east-1'},
                {'name': 'RESTIC_CACHE_DIR', 'value': '/tmp/restic-cache'}],
            'securityContext': {'allowPrivilegeEscalation': False, 'readOnlyRootFilesystem': True, 'capabilities': {'drop': ['ALL']}},
            'resources': {'requests': {'cpu': '100m', 'memory': '256Mi'}, 'limits': {'cpu': '1', 'memory': '1Gi'}},
            'volumeMounts': [{'name': 'backup', 'mountPath': '/backup', 'readOnly': True}, {'name': 'credentials', 'mountPath': '/etc/labweaver', 'readOnly': True}, {'name': 'tmp', 'mountPath': '/tmp'}]}],
        'volumes': [{'name': 'data', 'persistentVolumeClaim': {'claimName': 'headscale-data', 'readOnly': True}}, {'name': 'backup', 'emptyDir': {}}, {'name': 'credentials', 'secret': {'secretName': 'lw-headscale-backup', 'defaultMode': 0o400}}, {'name': 'tmp', 'emptyDir': {}}],
    }}}}}}
