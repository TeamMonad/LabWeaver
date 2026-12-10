"""M12 platform backup infrastructure (delivery plan 4.4).

The lw-backup namespace holds the platform's own encrypted restic repository:
a local-path volume pinned to the deployment-input backup node, the daily
full-backup CronJob (seven daily generations kept) and - only when the offsite
deployment inputs exist - the offsite copy CronJob. The daily job mounts the
NFS data share read-only, so every VM/network volume on lw-nfs-data is in the
same encrypted snapshot.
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
import secrets

from cluster_site import BACKUP_STORE

RESTIC_SCRIPT = '\n'.join((
    'set -eu',
    'mkdir -p /repo',
    # Initialize once; later runs back up the NFS data share.
    'restic snapshots --no-lock >/dev/null 2>&1 || restic init',
    'restic backup /nfs-data --tag scope=platform',
    'restic forget --keep-daily 7 --prune',
))

OFFSITE_SCRIPT = '\n'.join((
    'set -eu',
    # Copy every generation of the platform repository to the offsite bucket;
    # an empty repository simply copies nothing.
    'ids=$(restic snapshots --no-lock | awk \'NR>1 {print $1}\')',
    '[ -n "$ids" ] || exit 0',
    'for id in $ids; do',
    '  restic copy "$id" --repo2 "s3:https://${OFFSITE_ENDPOINT}/${OFFSITE_BUCKET}/platform"',
    'done',
))

# The init container copies the keys and produces a consistent database copy
# with SQLite's backup API (the same operation as `sqlite3 db ".backup"`), then
# drops the copied WAL/SHM files so a restored database never pairs a
# snapshot-consistent main file with a stale log. The PVC is mounted writable
# because SQLite requires a writable -shm to attach a WAL database; the
# control-plane pod is on the same node and only runs the read-only backup API.
HEADSCALE_SQLITE_SCRIPT = '\n'.join((
    'set -eu',
    'mkdir -p /backup',
    'cp -a /hs/. /backup/',
    'rm -f /backup/db.sqlite-wal /backup/db.sqlite-shm',
    'python3 - <<\'PY\'',
    'import sqlite3',
    "source = sqlite3.connect('/hs/db.sqlite')",
    "target = sqlite3.connect('/backup/db.sqlite')",
    'source.backup(target)',
    'target.close()',
    'source.close()',
    'print("sqlite backup complete")',
    'PY',
))

HEADSCALE_RESTIC_SCRIPT = '\n'.join((
    'set -eu',
    'restic snapshots --no-lock >/dev/null 2>&1 || restic init',
    'restic backup /backup --tag scope=headscale',
    'restic forget --keep-daily 7 --prune',
))

NFS_SHARE_PATH = '/var/lib/labweaver/data/nfs'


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
        {'name': 'RESTIC_PASSWORD2', 'valueFrom': {'secretKeyRef': {'name': 'lw-backup-restic', 'key': 'password'}}},
        {'name': 'OFFSITE_ENDPOINT', 'valueFrom': {'secretKeyRef': {'name': 'lw-backup-offsite', 'key': 'endpoint'}}},
        {'name': 'OFFSITE_BUCKET', 'valueFrom': {'secretKeyRef': {'name': 'lw-backup-offsite', 'key': 'bucket'}}},
        {'name': 'AWS_ACCESS_KEY_ID', 'valueFrom': {'secretKeyRef': {'name': 'lw-backup-offsite', 'key': 'access-key'}}},
        {'name': 'AWS_SECRET_ACCESS_KEY', 'valueFrom': {'secretKeyRef': {'name': 'lw-backup-offsite', 'key': 'secret-key'}}},
    ]))


def headscale_backup(apply, secret, lock, stage, vpn_namespace, stage_namespace, control_node, restic_password, get, sqlite_image=None):
    """Pins one daily consistent SQLite backup of the VPN namespace to the
    control-plane node and uploads it to the stage object store.

    The pod lives in the vpn namespace (the only place the headscale PVC can be
    mounted) and its images are allowed there through the backup-label branch of
    the namespace image fence. MinIO ingress is opened for exactly this
    namespace.
    """
    restic = lock['platform_container_images']['restic']
    sqlite_image = sqlite_image or lock['platform_container_images']['pi_base']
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
    repository = 's3:https://minio.' + stage_namespace + '.svc:9000/' + BACKUP_STORE['bucket'] + '/headscale/' + stage
    labels = {'app.kubernetes.io/part-of': 'labweaver-infrastructure', 'labweaver.io/stage': stage, 'app': 'lw-headscale-backup'}
    # NetworkPolicies are additive; the chart's stage-services policy only
    # admits the stage namespace and lw-ingress, so the VPN namespace needs its
    # own allowance for the object store.
    apply({'apiVersion': 'networking.k8s.io/v1', 'kind': 'NetworkPolicy', 'metadata': {'name': 'headscale-backup-to-minio', 'namespace': stage_namespace, 'labels': labels}, 'spec': {'podSelector': {'matchLabels': {'app': 'minio'}}, 'policyTypes': ['Ingress'], 'ingress': [{'from': [{'namespaceSelector': {'matchLabels': {'kubernetes.io/metadata.name': vpn_namespace}}}], 'ports': [{'port': 9000, 'protocol': 'TCP'}]}]}})
    apply({'apiVersion': 'batch/v1', 'kind': 'CronJob', 'metadata': {'name': 'headscale-backup', 'namespace': vpn_namespace, 'labels': labels}, 'spec': {'schedule': '53 3 * * *', 'concurrencyPolicy': 'Forbid', 'successfulJobsHistoryLimit': 1, 'failedJobsHistoryLimit': 1, 'jobTemplate': {'spec': {'backoffLimit': 1, 'activeDeadlineSeconds': 1800, 'ttlSecondsAfterFinished': 86400, 'template': {'metadata': {'labels': {**labels, 'labweaver.io/backup': 'true'}}, 'spec': {
        'nodeSelector': {'kubernetes.io/hostname': control_node},
        'tolerations': [{'key': 'node-role.kubernetes.io/control-plane', 'operator': 'Exists', 'effect': 'NoSchedule'}],
        'restartPolicy': 'Never',
        'automountServiceAccountToken': False,
        'priorityClassName': 'lw-user',
        'securityContext': {'runAsUser': 0, 'runAsGroup': 0, 'seccompProfile': {'type': 'RuntimeDefault'}},
        'initContainers': [{'name': 'sqlite-backup', 'image': sqlite_image, 'command': ['sh', '-c', HEADSCALE_SQLITE_SCRIPT], 'env': [{'name': 'PYTHONDONTWRITEBYTECODE', 'value': '1'}],
            'securityContext': {'allowPrivilegeEscalation': False, 'readOnlyRootFilesystem': True, 'capabilities': {'drop': ['ALL']}},
            'resources': {'requests': {'cpu': '100m', 'memory': '128Mi'}, 'limits': {'cpu': '500m', 'memory': '512Mi'}},
            'volumeMounts': [{'name': 'data', 'mountPath': '/hs'}, {'name': 'backup', 'mountPath': '/backup'}]}],
        'containers': [{'name': 'restic', 'image': restic, 'command': ['sh', '-c', HEADSCALE_RESTIC_SCRIPT],
            'env': [{'name': 'RESTIC_REPOSITORY', 'value': repository}, {'name': 'RESTIC_PASSWORD', 'valueFrom': {'secretKeyRef': {'name': 'lw-headscale-backup', 'key': 'password'}}},
                {'name': 'AWS_ACCESS_KEY_ID', 'valueFrom': {'secretKeyRef': {'name': 'lw-headscale-backup', 'key': 'access-key'}}},
                {'name': 'AWS_SECRET_ACCESS_KEY', 'valueFrom': {'secretKeyRef': {'name': 'lw-headscale-backup', 'key': 'secret-key'}}},
                {'name': 'SSL_CERT_FILE', 'value': '/etc/labweaver/ca.crt'}, {'name': 'AWS_DEFAULT_REGION', 'value': 'us-east-1'},
                {'name': 'RESTIC_CACHE_DIR', 'value': '/tmp/restic-cache'}],
            'securityContext': {'allowPrivilegeEscalation': False, 'readOnlyRootFilesystem': True, 'capabilities': {'drop': ['ALL']}},
            'resources': {'requests': {'cpu': '100m', 'memory': '256Mi'}, 'limits': {'cpu': '1', 'memory': '1Gi'}},
            'volumeMounts': [{'name': 'backup', 'mountPath': '/backup', 'readOnly': True}, {'name': 'credentials', 'mountPath': '/etc/labweaver', 'readOnly': True}, {'name': 'tmp', 'mountPath': '/tmp'}]}],
        'volumes': [{'name': 'data', 'persistentVolumeClaim': {'claimName': 'headscale-data'}}, {'name': 'backup', 'emptyDir': {}}, {'name': 'credentials', 'secret': {'secretName': 'lw-headscale-backup', 'defaultMode': 0o400}}, {'name': 'tmp', 'emptyDir': {}}],
    }}}}}})
