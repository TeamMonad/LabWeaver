"""M12 platform backup infrastructure (delivery plan 4.4).

The lw-backup namespace holds the platform's own encrypted restic repository:
a local-path volume pinned to the deployment-input backup node, the daily
full-backup CronJob (seven daily generations kept) and - only when the offsite
deployment inputs exist - the offsite copy CronJob. Database backups stay with
CNPG/Barman (the high_availability pins in deploy/versions.lock.yml); this
module never touches a CNPG cluster. Sandbox workspaces are never backed up
(their TTL is at most 24h); the per-project backup CronJobs are created at
runtime by the Resource worker from the same locked restic image.
"""
import secrets

RESTIC_SCRIPT = '\n'.join((
    'set -eu',
    'mkdir -p /repo /data',
    # Initialize once; later runs back up whatever operators or workers staged.
    'restic snapshots --no-lock >/dev/null 2>&1 || restic init',
    'restic backup /data --label scope=platform',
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


def backup(apply, namespace, secret, credentials, lock, config, site, private_file):
    restic = lock['platform_container_images']['restic']
    address = config.get('backupNodeAddress')
    if not address:
        raise ValueError('backupNodeAddress (the node whose local-path disk holds the backup repository) is required')
    node = site.node(address)
    password = credentials('backup-restic', lambda: {'password': secrets.token_urlsafe(32)})
    namespace('lw-backup')
    # local-path binds on first use; the CronJob nodeSelector pins the volume
    # to the deployment-input backup node.
    apply({'apiVersion': 'v1', 'kind': 'PersistentVolumeClaim', 'metadata': {'name': 'backup-repo', 'namespace': 'lw-backup'}, 'spec': {'accessModes': ['ReadWriteOnce'], 'storageClassName': 'local-path', 'resources': {'requests': {'storage': str(config.get('backupStorage', '100Gi'))}}}})
    # The repository password stays an independent Secret; no CronJob carries
    # credentials inline.
    secret('lw-backup-restic', 'lw-backup', {'password': password['password']})

    def cronjob(name, schedule, script, env):
        return {'apiVersion': 'batch/v1', 'kind': 'CronJob', 'metadata': {'name': name, 'namespace': 'lw-backup', 'labels': {'app': 'lw-backup', 'app.kubernetes.io/part-of': 'labweaver-infrastructure'}}, 'spec': {'schedule': schedule, 'concurrencyPolicy': 'Forbid', 'successfulJobsHistoryLimit': 3, 'failedJobsHistoryLimit': 3, 'jobTemplate': {'spec': {'template': {'metadata': {'labels': {'app': 'lw-backup'}}, 'spec': {'nodeSelector': {'kubernetes.io/hostname': node['name']}, 'restartPolicy': 'Never', 'automountServiceAccountToken': False, 'securityContext': {'runAsUser': 1000, 'runAsGroup': 1000, 'fsGroup': 1000, 'seccompProfile': {'type': 'RuntimeDefault'}}, 'containers': [{'name': 'restic', 'image': restic, 'command': ['sh', '-c', script], 'env': env, 'volumeMounts': [{'name': 'backup-repo', 'mountPath': '/repo'}], 'resources': {'requests': {'cpu': '100m', 'memory': '256Mi'}, 'limits': {'cpu': '2', 'memory': '2Gi'}}, 'securityContext': {'allowPrivilegeEscalation': False, 'capabilities': {'drop': ['ALL']}}}], 'volumes': [{'name': 'backup-repo', 'persistentVolumeClaim': {'claimName': 'backup-repo'}}]}}}}}}

    apply(cronjob('lw-backup-daily', '17 3 * * *', RESTIC_SCRIPT, [
        {'name': 'RESTIC_REPOSITORY', 'value': 'file:/repo'},
        {'name': 'RESTIC_PASSWORD', 'valueFrom': {'secretKeyRef': {'name': 'lw-backup-restic', 'key': 'password'}}},
    ]))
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
        {'name': 'RESTIC_REPOSITORY', 'value': 'file:/repo'},
        {'name': 'RESTIC_PASSWORD', 'valueFrom': {'secretKeyRef': {'name': 'lw-backup-restic', 'key': 'password'}}},
        {'name': 'RESTIC_PASSWORD2', 'valueFrom': {'secretKeyRef': {'name': 'lw-backup-restic', 'key': 'password'}}},
        {'name': 'OFFSITE_ENDPOINT', 'valueFrom': {'secretKeyRef': {'name': 'lw-backup-offsite', 'key': 'endpoint'}}},
        {'name': 'OFFSITE_BUCKET', 'valueFrom': {'secretKeyRef': {'name': 'lw-backup-offsite', 'key': 'bucket'}}},
        {'name': 'AWS_ACCESS_KEY_ID', 'valueFrom': {'secretKeyRef': {'name': 'lw-backup-offsite', 'key': 'access-key'}}},
        {'name': 'AWS_SECRET_ACCESS_KEY', 'valueFrom': {'secretKeyRef': {'name': 'lw-backup-offsite', 'key': 'secret-key'}}},
    ]))
