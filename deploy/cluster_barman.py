"""Stage-local physical PostgreSQL backups. No dependency on the public artifact store."""
from datetime import datetime, timezone
import json
import os
from pathlib import Path
import re
import secrets
import subprocess
import tempfile
import time

from cluster_bootstrap_checks import wait_forwarded_port

PLUGIN = 'barman-cloud.cloudnative-pg.io'
CLUSTER = 'clusters.postgresql.cnpg.io'
STORE = 'objectstores.barmancloud.cnpg.io'
BACKUP = 'backups.postgresql.cnpg.io'
SCHEDULE = 'scheduledbackups.postgresql.cnpg.io'
DATABASE = 'business-db'
ARCHIVE = 'business-db-archive'
RECOVERY = 'business-db-recovery'
DAILY = 'business-db-daily'
MINIO = 'barman-minio'
STAGES = ('test', 'prod')


def install_plugin(lock, download, helm, get):
    plugin = lock['high_availability']['barman']
    chart = download(plugin['chart_url'], plugin['chart_sha256'], 'plugin-barman-cloud.tgz')
    values = {}
    for field, key in [('image', 'image'), ('sidecarImage', 'sidecar_image')]:
        registry, image = plugin[key].split('/', 1)
        repo, tag = image.split(':', 1)
        if not re.fullmatch(re.escape(plugin['version']) + '@sha256:[0-9a-f]{64}', tag):
            raise ValueError('Barman images must match the version and digest lock')
        values[field] = {'registry': registry, 'repository': repo, 'tag': tag}
    helm('plugin-barman-cloud', chart, 'cnpg-system', values)
    require_plugin(lock, get)


def require_plugin(lock, get):
    plugin = lock['high_availability']['barman']
    deployment = get('deployment', 'plugin-barman-cloud', 'cnpg-system')
    config = get('configmap', 'plugin-barman-cloud-config', 'cnpg-system')
    if (not deployment or not deployment.get('status', {}).get('availableReplicas')
            or deployment['spec']['template']['spec']['containers'][0]['image'] != plugin['image']
            or not config or config['data']['SIDECAR_IMAGE'] != plugin['sidecar_image']
            or not get('crd', STORE)):
        raise ValueError('install the locked Barman plugin in cnpg-system before stage bootstrap')


def store_spec(stage, uid, name):
    # A newly initialized database with the same name must not append to (or
    # prune) its predecessor's archive. Only the archiver has delete rights.
    spec = {'configuration': {
        'destinationPath': f's3://lw-{stage}-barman/{uid}',
        'endpointURL': f'https://{MINIO}.lw-{stage}.svc:9000',
        'endpointCA': {'name': name, 'key': 'ca.crt'},
        's3Credentials': {
            'accessKeyId': {'name': name, 'key': 'access-key'},
            'secretAccessKey': {'name': name, 'key': 'secret-key'},
            'region': {'name': name, 'key': 'region'},
        },
        'wal': {'compression': 'gzip', 'maxParallel': 2},
        'data': {'compression': 'gzip', 'jobs': 2},
    }}
    if name == ARCHIVE:
        spec['retentionPolicy'] = '7d'
    return spec


def storage_plan(stage, config, site, cluster, get, kubectl):
    ns = 'lw-' + stage
    primary = get('pod', cluster['status']['currentPrimary'], ns)['spec']['nodeName']
    address = config.get('barmanNodeAddress', {}).get(stage)
    if address:
        node = site.node(address)['name']
    elif stage == 'test':
        node = next((n['name'] for n in site.workers if n['name'] != primary), None)
    else:
        node = site.node(config['backupNodeAddress'])['name']
    if node not in {n['name'] for n in site.workers} or (stage == 'test' and node == primary):
        raise ValueError('Barman requires a worker separate from the single test primary')
    size = config.get('barmanStorageGiB', {}).get(stage, 32 if stage == 'test' else 180)
    if type(size) is not int or size < 1:
        raise ValueError('barmanStorageGiB must map stages to positive integers')
    pvc = get('pvc', MINIO, ns)
    if pvc:
        selected = pvc['metadata'].get('annotations', {}).get('volume.kubernetes.io/selected-node')
        if (pvc['spec']['storageClassName'] != 'local-path' or (selected and selected != node)
                or (pvc['spec'].get('volumeName') and not selected)
                or pvc['spec']['resources']['requests']['storage'] != f'{size}Gi'):
            raise ValueError('refusing to move or resize an existing local Barman repository')
    else:
        # local-path requests are not reservations. Keep a nodefs safety margin
        # even if the hard bucket quota is filled; do not double-count on reruns.
        fs = json.loads(kubectl('get', '--raw=/api/v1/nodes/' + node + '/proxy/stats/summary'))['node']['fs']
        if fs['availableBytes'] - size * 1024**3 < max(fs['capacityBytes'] * 0.15, 20 * 1024**3):
            raise ValueError('insufficient nodefs headroom for the configured Barman quota')
    return node, size


def reconcile_server(stage, node, size, image, account, apply, secret, cert, kubectl):
    ns = 'lw-' + stage
    labels = {'app': MINIO, 'labweaver.io/stage': stage}
    meta = {'namespace': ns, 'name': MINIO, 'labels': labels}
    cert(MINIO, ns, [MINIO, MINIO + '.' + ns + '.svc'])
    secret(MINIO, ns, {'MINIO_ROOT_USER': account['root']['access-key'],
                       'MINIO_ROOT_PASSWORD': account['root']['secret-key']})
    apply({'apiVersion': 'v1', 'kind': 'PersistentVolumeClaim', 'metadata': meta, 'spec': {
        'accessModes': ['ReadWriteOnce'], 'storageClassName': 'local-path',
        'resources': {'requests': {'storage': f'{size}Gi'}},
    }})
    # No public listener, artifact credentials, NFS mount or cross-stage peer.
    apply({'apiVersion': 'networking.k8s.io/v1', 'kind': 'NetworkPolicy', 'metadata': meta, 'spec': {
        'podSelector': {'matchLabels': labels}, 'policyTypes': ['Ingress'],
        'ingress': [{'from': [{'podSelector': {'matchExpressions': [{'key': 'cnpg.io/cluster', 'operator': 'Exists'}]}}],
                     'ports': [{'port': 9000, 'protocol': 'TCP'}]}],
    }})
    apply({'apiVersion': 'v1', 'kind': 'Service', 'metadata': meta,
           'spec': {'selector': labels, 'ports': [{'name': 'https', 'port': 9000, 'targetPort': 9000}]}})
    pod = {
        'automountServiceAccountToken': False,
        'nodeSelector': {'kubernetes.io/hostname': node},
        'securityContext': {'runAsNonRoot': True, 'runAsUser': 1000, 'fsGroup': 1000,
                            'seccompProfile': {'type': 'RuntimeDefault'}},
        'containers': [{
            'name': 'minio', 'image': image, 'args': ['server', '/data', '--certs-dir', '/run/tls'],
            'envFrom': [{'secretRef': {'name': MINIO}}], 'env': [{'name': 'MINIO_BROWSER', 'value': 'off'}],
            'securityContext': {'allowPrivilegeEscalation': False, 'capabilities': {'drop': ['ALL']}},
            'readinessProbe': {'httpGet': {'scheme': 'HTTPS', 'path': '/minio/health/ready', 'port': 9000}},
            'resources': {'requests': {'cpu': '100m', 'memory': '256Mi'}, 'limits': {'cpu': '2', 'memory': '2Gi'}},
            'volumeMounts': [{'name': 'data', 'mountPath': '/data'}, {'name': 'tls', 'mountPath': '/run/tls', 'readOnly': True}],
        }],
        'volumes': [{'name': 'data', 'persistentVolumeClaim': {'claimName': MINIO}},
                    {'name': 'tls', 'secret': {'secretName': MINIO + '-tls', 'items': [
                        {'key': 'tls.crt', 'path': 'public.crt'}, {'key': 'tls.key', 'path': 'private.key'}]}}],
    }
    apply({'apiVersion': 'apps/v1', 'kind': 'Deployment', 'metadata': meta, 'spec': {
        'replicas': 1, 'strategy': {'type': 'Recreate'}, 'selector': {'matchLabels': labels},
        'template': {'metadata': {'labels': labels}, 'spec': pod},
    }})
    kubectl('-n', ns, 'rollout', 'status', 'deployment/' + MINIO, '--timeout=5m')


def bucket_policy(bucket, prefix, writable):
    arn = 'arn:aws:s3:::' + bucket
    actions = ['s3:GetObject']
    listing = ['s3:ListBucket', 's3:GetBucketLocation']
    if writable:
        listing.append('s3:ListBucketMultipartUploads')
        actions += ['s3:PutObject', 's3:DeleteObject', 's3:AbortMultipartUpload', 's3:ListMultipartUploadParts']
    return {'Version': '2012-10-17', 'Statement': [
        {'Effect': 'Allow', 'Action': listing, 'Resource': [arn]},
        {'Effect': 'Allow', 'Action': actions, 'Resource': [arn + '/' + prefix + '*']},
    ]}


def reconcile_user(mc, alias, name, account, policy, save, private):
    path = private / (name + '-policy.json')
    save(path, policy)
    mc('admin', 'policy', 'create', alias, name, str(path))
    mc('admin', 'user', 'add', alias, data=(account['access-key'] + '\n' + account['secret-key'] + '\n').encode())
    info = json.loads(mc('admin', 'user', 'info', alias, account['access-key'], '--json'))
    if info.get('memberOf') or info.get('policyName') not in (None, '', name):
        raise ValueError('unexpected MinIO backup account policy or group')
    if not info.get('policyName'):
        mc('admin', 'policy', 'attach', alias, name, '--user', account['access-key'])


def new_account():
    return {'access-key': secrets.token_hex(12), 'secret-key': secrets.token_urlsafe(32)}


def prepare_archive(stage, cluster, config, site, lock, ca, private, credentials, get, apply, cert,
                    secret, kubectl, download, run, save):
    ns = 'lw-' + stage
    uid = cluster['metadata']['uid']
    if (cluster['metadata'].get('annotations', {}).get('labweaver.io/managed-by') != 'v3-bootstrap'
            or cluster['metadata']['labels'].get('labweaver.io/stage') != stage
            or any(p['name'] != PLUGIN or p.get('parameters', {}).get('barmanObjectName') != ARCHIVE
                   for p in cluster['spec'].get('plugins', []))):
        raise ValueError('refusing to replace an unmanaged cluster or foreign archive configuration')
    store = get(STORE, ARCHIVE, ns)
    if store and store['spec']['configuration']['destinationPath'] != store_spec(stage, uid, ARCHIVE)['configuration']['destinationPath']:
        raise ValueError('archive belongs to a different database UID; preserve it and review before reinitializing')
    node, size = storage_plan(stage, config, site, cluster, get, kubectl)
    key = 'barman-' + stage
    if get('pvc', MINIO, ns) and not (private / (key + '.json')).exists():
        raise ValueError('existing Barman repository requires its original protected account file')
    names = [ARCHIVE, RECOVERY] if stage == 'test' else [ARCHIVE]
    account = credentials(key, lambda: {name: new_account() for name in ['root', *names]})
    reconcile_server(stage, node, size, lock['platform_foundation']['minio'], account, apply, secret, cert, kubectl)
    tool = lock['platform_foundation']['admin_tools']['minio_client']
    client = download(tool['linux_amd64_url'], tool['linux_amd64_sha256'], 'mc')
    client.chmod(0o700)
    port = 19101 if stage == 'test' else 19102
    host = f'{MINIO}.{ns}.svc:{port}'
    bucket = ns + '-barman'
    root = account['root']
    env = {**os.environ, 'MC_HOST_archive': f"https://{root['access-key']}:{root['secret-key']}@{host}",
           'NO_PROXY': '*', 'no_proxy': '*'}
    forward = subprocess.Popen(['kubectl', '--kubeconfig', os.environ['KUBECONFIG'], '-n', ns, 'port-forward',
                                '--address=127.0.0.1', 'service/' + MINIO, str(port) + ':9000'],
                               stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    try:
        wait_forwarded_port(forward, port)
        with tempfile.TemporaryDirectory(dir=private) as directory:
            certs = Path(directory) / 'certs/CAs'
            certs.mkdir(parents=True)
            (certs / 'stage.crt').write_text(ca)

            def mc(*args, data=None):
                return run([str(client), '--config-dir', directory, '--resolve', host + '=127.0.0.1', *args], data, env)

            mc('mb', '--ignore-existing', 'archive/' + bucket)
            mc('quota', 'set', 'archive/' + bucket, '--size', f'{size}GiB')
            for name in names:
                reconcile_user(mc, 'archive', ns + '-' + name, account[name],
                               bucket_policy(bucket, uid + '/', name == ARCHIVE), save, private)
    finally:
        forward.terminate()
        forward.wait(timeout=10)
    for name in names:
        secret(name, ns, {**account[name], 'ca.crt': ca, 'region': 'us-east-1'})
        apply({'apiVersion': 'barmancloud.cnpg.io/v1', 'kind': 'ObjectStore',
               'metadata': {'name': name, 'namespace': ns}, 'spec': store_spec(stage, uid, name)})


def completed_backup(backups, cluster, schedule):
    candidates = []
    for backup in backups:
        status = backup.get('status', {})
        spec = backup['spec']
        metadata = status.get('pluginMetadata', {})
        if (spec['cluster']['name'] == DATABASE and spec.get('method') == 'plugin'
                and spec.get('pluginConfiguration', {}).get('name') == PLUGIN
                and metadata.get('clusterUID') == cluster['metadata']['uid']
                and any(ref['uid'] == schedule['metadata']['uid'] for ref in backup['metadata'].get('ownerReferences', []))
                and status.get('phase') == 'completed' and status.get('stoppedAt')
                and re.fullmatch(r'\d{8}T\d{6}', status.get('backupId', ''))):
            candidates.append(backup)
    return max(candidates, key=lambda b: b['status']['stoppedAt'], default=None)


def schedule_backups(stage, uid, lock, get, kubectl, apply):
    ns = 'lw-' + stage
    # Ready may still describe the previous primary immediately after Helm
    # upgrades the CR. Do not fire the first backup before the sidecar rollout.
    deadline = time.monotonic() + 900
    while True:
        cluster = get(CLUSTER, DATABASE, ns)
        if cluster['metadata']['uid'] != uid:
            raise ValueError('database changed during Barman rollout')
        status = cluster.get('status', {})
        pod = get('pod', status['currentPrimary'], ns) if status.get('currentPrimary') else None
        if pod and status.get('readyInstances') == cluster['spec']['instances']:
            spec = pod['spec']
            if any(c['image'] == lock['high_availability']['barman']['sidecar_image']
                   for c in spec['containers'] + spec.get('initContainers', [])):
                break
        if time.monotonic() > deadline:
            raise ValueError('Barman sidecar did not become ready on the database primary')
        time.sleep(5)
    apply({'apiVersion': 'postgresql.cnpg.io/v1', 'kind': 'ScheduledBackup',
           'metadata': {'name': DAILY, 'namespace': ns}, 'spec': {
               'cluster': {'name': DATABASE}, 'method': 'plugin', 'pluginConfiguration': {'name': PLUGIN},
               'schedule': '0 15 1 * * *' if stage == 'prod' else '0 15 2 * * *',
               'immediate': True, 'backupOwnerReference': 'self', 'target': 'primary',
           }})
    schedule = get(SCHEDULE, DAILY, ns)
    deadline = time.monotonic() + 900
    while True:
        backups = json.loads(kubectl('-n', ns, 'get', BACKUP, '-o', 'json'))['items']
        backup = completed_backup(backups, cluster, schedule)
        if backup:
            finished = datetime.fromisoformat(backup['status']['stoppedAt'].replace('Z', '+00:00'))
            if (datetime.now(timezone.utc) - finished).total_seconds() > 26 * 3600:
                raise ValueError('scheduled Barman backups are stale: ' + ns + '/' + DAILY)
            current = get(CLUSTER, DATABASE, ns)
            archiving = any(c['type'] == 'ContinuousArchiving' and c['status'] == 'True'
                            for c in current['status'].get('conditions', []))
            if current['metadata']['uid'] == uid and archiving:
                print('Barman scheduled base backup UID=' + backup['metadata']['uid'] + ' ID=' + backup['status']['backupId'])
                return
        if time.monotonic() > deadline:
            raise ValueError('no completed Barman scheduled backup; inspect ' + ns + '/' + DAILY)
        time.sleep(5)
