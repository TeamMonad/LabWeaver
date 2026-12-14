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
        if not config.get('backupNodeAddress'):
            raise ValueError('set backupNodeAddress or barmanNodeAddress.prod before provisioning Barman')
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


def scoped_account(mc, alias, name, policy, credentials, save, private):
    # Let MinIO create the policy-restricted principal. Never pass either
    # credential in argv, even when (re)attaching a policy.
    def create():
        path = private / (name + '-policy.json')
        save(path, policy)
        result = json.loads(mc('admin', 'accesskey', 'create', alias + '/', '--name', name, '--policy', str(path), '--json'))
        return {'access-key': result['accessKey'], 'secret-key': result['secretKey'], 'policy': policy}

    account = credentials(name, create)
    if account.get('policy') != policy:
        raise ValueError('stored backup access policy differs; refusing implicit credential rotation')
    return {key: account[key] for key in ('access-key', 'secret-key')}


def new_account():
    return {'access-key': secrets.token_hex(12), 'secret-key': secrets.token_urlsafe(32)}


def require_rollout_ready(stage, cluster, *, before_supervision=False):
    spec, status = cluster['spec'], cluster['status']
    if status.get('readyInstances') != spec['instances'] or spec.get('backup', {}).get('barmanObjectStore'):
        raise ValueError('requires a healthy cluster without another archiver')
    if stage == 'prod':
        if (spec['instances'] < 2 or len(status.get('instanceNames', [])) != spec['instances']
                or status.get('currentPrimary') not in status['instanceNames']
                or spec.get('primaryUpdateStrategy') != ('unsupervised' if before_supervision else 'supervised')):
            raise ValueError('prod requires a ready standby and the expected primary update strategy')


def require_prod_replication(cluster, get, kubectl):
    status = cluster['status']
    primary = status['currentPrimary']
    names = set(status['instanceNames'])
    if (len(names) != cluster['spec']['instances'] or status.get('targetPrimary') != primary
            or not any(c['type'] == 'Ready' and c['status'] == 'True' for c in status.get('conditions', []))):
        raise ValueError('production database is not ready or a primary change is in progress')
    replicas = set()
    nodes = set()
    for name in names:
        pod = get('pod', name, 'lw-prod')
        if (not pod or pod['metadata'].get('deletionTimestamp')
                or pod['metadata']['labels'].get('cnpg.io/cluster') != DATABASE
                or not any(r.get('controller') and r['uid'] == cluster['metadata']['uid']
                           for r in pod['metadata'].get('ownerReferences', []))
                or not any(c['type'] == 'Ready' and c['status'] == 'True' for c in pod['status'].get('conditions', []))
                or pod['spec']['nodeName'] in nodes):
            raise ValueError('production instances must be owned, Ready and on separate nodes')
        nodes.add(pod['spec']['nodeName'])
        if name != primary:
            replicas.add((name, pod['status']['podIP']))
    # Read PostgreSQL replication metadata only. Every expected standby must
    # have replayed a recently sampled primary flush position, not just connect.
    sql = r"""BEGIN READ ONLY;
SET LOCAL statement_timeout = '5s';
SELECT pg_current_wal_flush_lsn() AS barrier \gset
SELECT application_name, host(client_addr) FROM pg_stat_replication
WHERE NOT pg_is_in_recovery() AND state = 'streaming'
  AND replay_lsn >= :'barrier'::pg_lsn AND reply_time >= now() - interval '30 seconds';
COMMIT;
"""
    result = kubectl('-n', 'lw-prod', 'exec', '-i', primary, '-c', 'postgres', '--',
                     'psql', '-XqAt', '-v', 'ON_ERROR_STOP=1', '-d', 'postgres', '-f', '-', data=sql.encode())
    streaming = {tuple(line.split('|')) for line in result.decode().splitlines()}
    if not replicas or not replicas.issubset(streaming):
        raise ValueError('production standby has not confirmed replay of the primary WAL position')


def supervise_prod(uid, version, config, site, private, get, kubectl):
    cluster = get(CLUSTER, DATABASE, 'lw-prod')
    if (not cluster or cluster['metadata']['uid'] != uid or cluster['metadata']['resourceVersion'] != version
            or cluster['spec'].get('plugins')):
        raise ValueError('approved production database revision required before first plugin registration')
    archive_preflight('prod', cluster, config, site, private, get, kubectl, before_supervision=True)
    fenced_patch('lw-prod', cluster, kubectl, [
        {'op': 'test', 'path': '/spec/primaryUpdateStrategy', 'value': 'unsupervised'},
        {'op': 'replace', 'path': '/spec/primaryUpdateStrategy', 'value': 'supervised'},
    ])


def archive_preflight(stage, cluster, config, site, private, get, kubectl, *, before_supervision=False):
    ns = 'lw-' + stage
    uid = cluster['metadata']['uid']
    if (cluster['metadata'].get('deletionTimestamp')
            or cluster['metadata'].get('annotations', {}).get('labweaver.io/managed-by') != 'v3-bootstrap'
            or cluster['metadata']['labels'].get('labweaver.io/stage') != stage
            or any(p['name'] != PLUGIN or p.get('parameters', {}).get('barmanObjectName') != ARCHIVE
                   for p in cluster['spec'].get('plugins', []))):
        raise ValueError('refusing to replace an unmanaged cluster or foreign archive configuration')
    if not any(p.get('isWALArchiver') for p in cluster['spec'].get('plugins', [])):
        require_rollout_ready(stage, cluster, before_supervision=before_supervision)
    store = get(STORE, ARCHIVE, ns)
    if store and store['spec']['configuration']['destinationPath'] != store_spec(stage, uid, ARCHIVE)['configuration']['destinationPath']:
        raise ValueError('archive belongs to a different database UID; preserve it and review before reinitializing')
    node, size = storage_plan(stage, config, site, cluster, get, kubectl)
    key = 'barman-' + stage
    if get('pvc', MINIO, ns) and not (private / (key + '.json')).exists():
        raise ValueError('existing Barman repository requires its original protected account file')
    names = [ARCHIVE, RECOVERY] if stage == 'test' else [ARCHIVE]
    for name in names:
        if not (private / (ns + '-' + name + '.json')).exists() and kubectl(
                '-n', ns, 'get', 'secret', name, '--ignore-not-found', '-o', 'name').strip():
            raise ValueError('restore the protected Barman principal file before rerunning bootstrap')
    if stage == 'prod' and not cluster['spec'].get('plugins'):
        require_prod_replication(cluster, get, kubectl)
    return node, size, key, names


def prepare_archive(stage, cluster, config, site, lock, ca, private, credentials, get, apply, cert,
                    secret, kubectl, download, save):
    ns = 'lw-' + stage
    uid = cluster['metadata']['uid']
    node, size, key, names = archive_preflight(stage, cluster, config, site, private, get, kubectl)
    account = credentials(key, lambda: {'root': new_account()})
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

            def mc(*args):
                result = subprocess.run([str(client), '--config-dir', directory, '--resolve', host + '=127.0.0.1', *args],
                                        env=env, capture_output=True)
                if result.returncode:
                    raise RuntimeError('Barman MinIO administration failed during ' + args[0])
                return result.stdout

            mc('mb', '--ignore-existing', 'archive/' + bucket)
            mc('quota', 'set', 'archive/' + bucket, '--size', f'{size}GiB')
            for name in names:
                account[name] = scoped_account(mc, 'archive', ns + '-' + name,
                                               bucket_policy(bucket, uid + '/', name == ARCHIVE),
                                               credentials, save, private)
    finally:
        forward.terminate()
        forward.wait(timeout=10)
    for name in names:
        secret(name, ns, {**account[name], 'ca.crt': ca, 'region': 'us-east-1'})
        apply({'apiVersion': 'barmancloud.cnpg.io/v1', 'kind': 'ObjectStore',
               'metadata': {'name': name, 'namespace': ns}, 'spec': store_spec(stage, uid, name)})


def fenced_patch(ns, cluster, kubectl, changes):
    if changes:
        patch = [{'op': 'test', 'path': '/metadata/' + key, 'value': cluster['metadata'][key]}
                 for key in ('uid', 'resourceVersion')]
        kubectl('-n', ns, 'patch', CLUSTER, DATABASE, '--type=json', '-p', json.dumps(patch + changes))


def register_sidecars(stage, uid, lock, get, kubectl):
    # Enabling WAL while the old primary has no plugin socket can block its
    # shutdown on archive_command. Register the plugin first; only take over
    # archiving once every instance, including the primary, runs the sidecar.
    ns = 'lw-' + stage
    image = lock['high_availability']['barman']['sidecar_image']
    deadline = time.monotonic() + 900
    while True:
        current = get(CLUSTER, DATABASE, ns)
        if current['metadata']['uid'] != uid or current['metadata'].get('deletionTimestamp'):
            raise ValueError('database identity changed during Barman registration')
        spec, status = current['spec'], current['status']
        plugins = spec.get('plugins', [])
        if plugins and (len(plugins) != 1 or plugins[0]['name'] != PLUGIN or not plugins[0].get('enabled', True)
                        or plugins[0].get('parameters') != {'barmanObjectName': ARCHIVE}):
            raise ValueError('refusing to replace existing CNPG plugins')
        ready = status.get('readyInstances') == spec['instances']
        if not plugins:
            require_rollout_ready(stage, current)
            if stage == 'prod':
                require_prod_replication(current, get, kubectl)
            registration = {'name': PLUGIN, 'enabled': True, 'isWALArchiver': False,
                            'parameters': {'barmanObjectName': ARCHIVE}}
            fenced_patch(ns, current, kubectl, [{'op': 'add', 'path': '/spec/plugins', 'value': [registration]}])
        elif ready and len(status.get('instanceNames', [])) == spec['instances']:
            prepared = set()
            for name in status['instanceNames']:
                pod = get('pod', name, ns)
                if not pod or pod['metadata'].get('deletionTimestamp'):
                    continue
                containers = pod['spec']['containers'] + pod['spec'].get('initContainers', [])
                states = pod['status'].get('containerStatuses', []) + pod['status'].get('initContainerStatuses', [])
                if any(c['image'] == image and any(s['name'] == c['name'] and s['ready'] for s in states)
                       for c in containers):
                    prepared.add(name)
            if len(prepared) == spec['instances']:
                if not plugins[0].get('isWALArchiver'):
                    require_rollout_ready(stage, current)
                    if stage == 'prod':
                        require_prod_replication(current, get, kubectl)
                return current
            if (stage == 'prod' and spec.get('primaryUpdateStrategy') == 'supervised'
                    and set(status['instanceNames']) - prepared == {status['currentPrimary']}):
                raise ValueError('supervised update: verify standby replication and promote a prepared standby, then resume')
        if time.monotonic() > deadline:
            raise ValueError('Barman sidecar did not become ready on every database instance')
        time.sleep(5)


def enable_test_archive(uid, lock, get, kubectl):
    current = register_sidecars('test', uid, lock, get, kubectl)
    meta, spec = current['metadata'], current['spec']
    patch = []
    if meta['annotations'].get('labweaver.io/barman') != 'enabled':
        patch.append({'op': 'add', 'path': '/metadata/annotations/labweaver.io~1barman', 'value': 'enabled'})
    if spec['postgresql']['parameters'].get('archive_timeout') != '60s':
        patch.append({'op': 'add', 'path': '/spec/postgresql/parameters/archive_timeout', 'value': '60s'})
    if not spec['plugins'][0].get('isWALArchiver'):
        patch.append({'op': 'add', 'path': '/spec/plugins/0/isWALArchiver', 'value': True})
    fenced_patch('lw-test', current, kubectl, patch)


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
    cluster = register_sidecars(stage, uid, lock, get, kubectl)
    if not cluster['spec']['plugins'][0].get('isWALArchiver'):
        raise ValueError('Barman WAL archiving is not enabled')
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
