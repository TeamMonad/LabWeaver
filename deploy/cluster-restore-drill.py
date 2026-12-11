#!/usr/bin/env python3
"""Restore actual test backups, never a copy of a live database.

For PITR, perform a real audited user action in the test portal/API at each
BEFORE and AFTER prompt. Use --marker-kind to require a specific audit event.
The source is read-only. Do not run a migration, failover or other drill during
measurement. Restore Jobs and the isolated one-instance CNPG cluster are
create-only and removed by UID. No external client/device is reconfigured.
"""
import argparse
from datetime import datetime
import json
from pathlib import Path
import re
import signal
import subprocess
import sys
import time
import uuid

import yaml

sys.path.insert(0, str(Path(__file__).resolve().parent))
import cluster_barman as barman  # noqa: E402
from cluster_backup import HASH_FILE  # noqa: E402
from cluster_site import BACKUP_STORE  # noqa: E402

NS = 'lw-test'
BACKUP_NS = 'lw-backup'
LABEL = 'labweaver.io/restore-drill'
POLICY = 'ciliumnetworkpolicies.cilium.io'
# Only resources created by this invocation may be deleted, and only by UID.
RESOURCES = {
    'Cluster': (barman.CLUSTER, '/apis/postgresql.cnpg.io/v1', 'clusters'),
    'CiliumNetworkPolicy': (POLICY, '/apis/cilium.io/v2', 'ciliumnetworkpolicies'),
    'Job': ('job', '/apis/batch/v1', 'jobs'),
}


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def timestamp(value):
    return datetime.fromisoformat(value.replace('Z', '+00:00'))


def fingerprint(table, order):
    # PostgreSQL hashes the canonical complete rows, not just IDs or counts.
    # The client receives no application records or user data.
    return f"""(SELECT json_build_object('rows', count(*), 'sha256',
        encode(sha256(string_agg(sha256(convert_to(to_jsonb(t)::text, 'UTF8')),
                                ''::bytea ORDER BY {order})), 'hex')) FROM {table} AS t)"""


LEDGERS = "json_build_object('audit', " + fingerprint('platform.audit_events', 't.at,t.id') + \
          ", 'credits', " + fingerprint('resource.credit_entries', 't.id') + ')'


def recovery_cluster(name, source, backup_id, target):
    return {'apiVersion': 'postgresql.cnpg.io/v1', 'kind': 'Cluster',
            'metadata': {'name': name, 'namespace': NS}, 'spec': {
                'instances': 1, 'imageName': source['spec']['imageName'], 'enableSuperuserAccess': False,
                'storage': {'storageClass': 'local-path', 'size': source['spec']['storage']['size']},
                'affinity': {'nodeSelector': {'labweaver.io/worker': 'true'}},
                'resources': source['spec']['resources'],
                'postgresql': {'pg_hba': ['host all all all reject', 'host replication all all reject']},
                'bootstrap': {'recovery': {'source': 'origin', 'recoveryTarget': {
                    'backupID': backup_id, 'targetTime': target, 'targetTLI': str(source['status']['timelineID']),
                }}},
                # No plugins/WAL archiver, replication connection, source PVC,
                # superuser secret or write-capable S3 principal on this cluster.
                'externalClusters': [{'name': 'origin', 'plugin': {'name': barman.PLUGIN, 'parameters': {
                    'barmanObjectName': barman.RECOVERY, 'serverName': barman.DATABASE,
                }}}],
            }}


def recovery_policy(name):
    # stage-services admits same-namespace traffic additively. A Cilium deny
    # takes precedence, including for the generated *-rw Service. Verification
    # uses only a local PostgreSQL socket via exec, never a network connection.
    return {'apiVersion': 'cilium.io/v2', 'kind': 'CiliumNetworkPolicy',
            'metadata': {'name': name, 'namespace': NS}, 'spec': {
                'endpointSelector': {'matchLabels': {'cnpg.io/cluster': name}},
                'ingressDeny': [{'fromEntities': ['all'], 'toPorts': [{'ports': [{'port': '5432', 'protocol': 'TCP'}]}]}],
                'ingress': [{'fromEndpoints': [{'matchLabels': {'k8s:io.kubernetes.pod.namespace': 'cnpg-system'}}],
                             'toPorts': [{'ports': [{'port': '8000', 'protocol': 'TCP'}]}]}],
                'egress': [
                    {'toEntities': ['kube-apiserver']},
                    {'toEndpoints': [{'matchLabels': {'k8s:io.kubernetes.pod.namespace': 'kube-system', 'k8s-app': 'kube-dns'}}],
                     'toPorts': [{'ports': [{'port': '53', 'protocol': 'UDP'}, {'port': '53', 'protocol': 'TCP'}]}]},
                    {'toEndpoints': [{'matchLabels': {'app': barman.MINIO, 'k8s:io.kubernetes.pod.namespace': NS}}],
                     'toPorts': [{'ports': [{'port': '9000', 'protocol': 'TCP'}]}]},
                ],
            }}


class Drill:
    def __init__(self, args):
        self.args = args
        self.id = uuid.uuid4().hex[:20]
        self.name = 'lw-pitr-' + self.id
        self.created = []
        self.kube = ['kubectl', '--request-timeout=90s']
        if args.kubeconfig:
            self.kube += ['--kubeconfig', args.kubeconfig]
        self.lock = yaml.safe_load(Path(__file__).with_name('versions.lock.yml').read_text())

    def kubectl(self, *argv, data=None):
        result = subprocess.run([*self.kube, *argv], input=data, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        if result.returncode:
            # Never relay arbitrary kubectl output, SQL errors, or container logs.
            reason = re.search(rb'Error from server [(]([A-Za-z]+)[)]', result.stderr)
            detail = reason[1].decode() if reason else 'exit ' + str(result.returncode)
            raise RuntimeError('kubectl ' + ' '.join(argv[:4]) + ' failed (' + detail + ')')
        return result.stdout

    def get(self, kind, name, ns=NS):
        raw = self.kubectl('get', kind, name, *(['-n', ns] if ns else []), '--ignore-not-found', '-o', 'json')
        return json.loads(raw) if raw else None

    def required(self, kind, name, ns=NS):
        obj = self.get(kind, name, ns)
        require(obj and not obj['metadata'].get('deletionTimestamp'), kind + '/' + name + ' is missing or terminating')
        return obj

    def create(self, obj):
        kind, meta = obj['kind'], obj['metadata']
        ns, name = meta['namespace'], meta['name']
        if kind == 'Job':
            allowed = {NS, BACKUP_NS}
            if self.args.project:
                allowed.add(NS + '-p-' + self.args.project.hex)
            require(ns in allowed and name.endswith('-' + self.id), 'refusing a non-drill Job')
        else:
            require(ns == NS and name == self.name and kind in RESOURCES, 'refusing a non-test restore object')
        meta['labels'] = {LABEL: self.id, 'labweaver.io/stage': 'test'}
        result = json.loads(self.kubectl('create', '-n', ns, '-f', '-', '-o', 'json', data=json.dumps(obj).encode()))
        uid = result['metadata']['uid']
        self.created.append((kind, ns, name, uid))
        print(f'created {kind} {ns}/{name} uid={uid}', flush=True)
        return uid

    def cleanup(self):
        errors = []
        created, self.created = self.created, []
        for kind, ns, name, uid in reversed(created):
            resource, base, plural = RESOURCES[kind]
            try:
                if kind == 'CiliumNetworkPolicy':
                    require(not self.get(barman.CLUSTER, name, ns), 'retaining isolation for unconfirmed cluster ' + name)
                obj = self.get(resource, name, ns)
                if obj:
                    meta = obj['metadata']
                    require(meta['uid'] == uid and meta['labels'].get(LABEL) == self.id,
                            'identity mismatch; refusing deletion: ' + ns + '/' + name)
                    body = {'apiVersion': 'v1', 'kind': 'DeleteOptions', 'preconditions': {'uid': uid},
                            'propagationPolicy': 'Foreground'}
                    self.kubectl('delete', '--raw=' + base + '/namespaces/' + ns + '/' + plural + '/' + name,
                                 '-f', '-', data=json.dumps(body).encode())
                    deadline = time.monotonic() + 180
                    while self.get(resource, name, ns):
                        require(time.monotonic() < deadline, 'timed out removing ' + name)
                        time.sleep(2)
                if kind == 'Cluster':
                    for item in ('pods', 'pvc'):
                        left = self.kubectl('get', item, '-n', NS, '-l', 'cnpg.io/cluster=' + name, '-o', 'name')
                        require(not left.strip(), 'orphaned ' + item + ' for ' + name + '; inspect ownership')
            except RuntimeError as error:
                errors.append(str(error))
                if kind == 'Cluster':
                    # Never remove the network fence under a live/replaced cluster.
                    break
        require(not errors, '; '.join(errors))

    def run(self):
        namespace = self.required('namespace', NS, None)
        require(namespace['metadata']['labels'].get('labweaver.io/stage') == 'test', 'lw-test stage label mismatch')
        if self.args.scope in ('all', 'database'):
            self.pitr()
            # Do not leave a recovered copy online while verifying files.
            self.cleanup()
        if self.args.scope != 'database':
            cron = self.required('cronjob', 'headscale-backup', NS + '-vpn')
            self.python_image = cron['spec']['jobTemplate']['spec']['template']['spec']['initContainers'][0]['image']
            require(re.fullmatch(r'.+/labweaver/migration@sha256:[a-f0-9]{64}', self.python_image)
                    or self.python_image == self.lock['platform_container_images']['pi_base'], 'untrusted SQLite image')
            if self.args.scope in ('all', 'platform'):
                self.platform()
            if self.args.scope in ('all', 'headscale'):
                self.headscale()
            if self.args.project:
                self.volume()

    def primary(self, cluster):
        name = cluster['metadata']['name']
        pod = self.required('pod', cluster['status']['currentPrimary'])
        require(pod['metadata']['labels'].get('cnpg.io/cluster') == name and
                any(ref['uid'] == cluster['metadata']['uid'] for ref in pod['metadata']['ownerReferences']),
                'primary is not owned by ' + name)
        return pod['metadata']['name']

    def sql(self, pod, expression):
        # The only SQL entrypoint, including on the isolated recovery instance.
        query = f"""BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY;
SET LOCAL TIME ZONE 'UTC'; SET LOCAL statement_timeout = '60s';
SELECT json_build_object('system', (pg_control_system()).system_identifier::text,
 'standby', pg_is_in_recovery(), 'clock', clock_timestamp(), 'value', {expression});
COMMIT;
"""
        result = json.loads(self.kubectl('exec', '-n', NS, '-i', pod, '-c', 'postgres', '--', 'psql', '-XqAt',
                                         '-v', 'ON_ERROR_STOP=1', '-d', 'labweaver', '-f', '-', data=query.encode()))
        require(not result['standby'] and result['system'] == self.source['status']['systemID'],
                'database system ID differs or primary is still in recovery')
        return result

    def wait_marker(self, phase, since):
        # Only genuine user/administrator audit events qualify; workers and
        # synthetic SQL writes must not make a quiet cluster pass.
        condition = f"AND kind = '{self.args.marker_kind}'" if self.args.marker_kind else ''
        after = timestamp(since).isoformat()
        print(f'{phase}: perform a new audited user API action in lw-test now (after {after})', flush=True)
        deadline = time.monotonic() + self.args.timeout
        while True:
            sample = self.sql(self.writer, f"""(SELECT json_build_object('id', id, 'at', at,
              'sha256', encode(sha256(convert_to(to_jsonb(e)::text,'UTF8')), 'hex'),
              'segment', pg_walfile_name(pg_current_wal_insert_lsn()))
              FROM platform.audit_events e WHERE at > '{after}'::timestamptz AND at < statement_timestamp()
              AND actor_kind IN ('user','platform_admin','org_admin') {condition}
              ORDER BY at,id LIMIT 1)""")
            if sample['value']:
                marker = sample['value']
                marker['id'] = str(uuid.UUID(marker['id']))
                print(f"{phase}: observed at={marker['at']} sha256={marker['sha256']} WAL={marker['segment']}", flush=True)
                return marker
            require(time.monotonic() < deadline, phase + ' audit event not observed')
            time.sleep(2)

    def wait_wal(self, segment):
        deadline = time.monotonic() + self.args.timeout
        while True:
            sample = self.sql(self.writer, '(SELECT last_archived_wal FROM pg_stat_archiver)')
            archived = sample['value'] or ''
            if re.fullmatch('[0-9A-F]{24}', archived) and archived[:8] == segment[:8] and archived >= segment:
                print('archived through WAL=' + archived)
                return sample['clock']
            require(time.monotonic() < deadline, 'post-target WAL not archived: ' + segment)
            time.sleep(3)

    def pitr(self):
        barman.require_plugin(self.lock, self.get)
        self.source = self.required(barman.CLUSTER, barman.DATABASE)
        uid = self.source['metadata']['uid']
        require(self.source['metadata'].get('labels', {}).get('labweaver.io/stage') == 'test'
                and self.source['metadata'].get('annotations', {}).get('labweaver.io/managed-by') == 'v3-bootstrap',
                'unmanaged test source database')
        self.writer = self.primary(self.source)
        require(self.source['spec']['imageName'] == self.lock['high_availability']['cnpg']['postgres_image'],
                'test database image does not match the lock')
        require(any(p['name'] == barman.PLUGIN and p.get('isWALArchiver') and
                    p['parameters']['barmanObjectName'] == barman.ARCHIVE for p in self.source['spec'].get('plugins', [])),
                'the test cluster does not have the required WAL archiver')
        for name in (barman.ARCHIVE, barman.RECOVERY):
            store = self.required(barman.STORE, name)
            expected = barman.store_spec('test', uid, name)
            config = store['spec']['configuration']
            require(all(config.get(k) == expected['configuration'][k] for k in ('destinationPath', 'endpointURL', 'endpointCA', 's3Credentials'))
                    and store['spec'].get('retentionPolicy') == expected.get('retentionPolicy'), 'wrong archive or retention: ' + name)
        schedule = self.required(barman.SCHEDULE, barman.DAILY)
        require(not schedule['spec'].get('suspend'), 'scheduled backups are suspended')
        backups = json.loads(self.kubectl('get', barman.BACKUP, '-n', NS, '-o', 'json'))['items']
        backup = barman.completed_backup(backups, self.source, schedule)
        require(backup, 'no completed Barman schedule backup for the current test database UID')
        status = backup['status']
        start = self.sql(self.writer, 'pg_current_wal_insert_lsn()')['clock']
        age = (timestamp(start) - timestamp(status['stoppedAt'])).total_seconds()
        require(0 <= age < 26 * 3600, 'scheduled backup is stale or clocks disagree')
        print(f"source uid={uid} base uid={backup['metadata']['uid']} id={status['backupId']} stoppedAt={status['stoppedAt']}")
        before = self.wait_marker('BEFORE', start)
        frame = self.sql(self.writer, LEDGERS)
        target = timestamp(frame['clock']).isoformat(timespec='microseconds')
        expected = frame['value']
        require(all(t['rows'] and t['sha256'] for t in expected.values()), 'audit and Credits ledgers must both have real rows')
        require(self.sql(self.writer, LEDGERS)['value'] == expected,
                'ledgers changed across the target timestamp; repeat with a quiet target window')
        print('recovery target=' + target, flush=True)
        after = self.wait_marker('AFTER', target)
        require(before['id'] != after['id'] and timestamp(before['at']) < timestamp(target) < timestamp(after['at']),
                'audit markers do not bracket the target')
        incident = self.wait_wal(after['segment'])
        started = time.monotonic()
        require(timestamp(incident) > timestamp(after['at']), 'database clock moved backwards')
        current = self.required(barman.CLUSTER, barman.DATABASE)
        require(current['metadata']['uid'] == uid and current['status']['timelineID'] == self.source['status']['timelineID']
                and self.primary(current) == self.writer, 'source identity changed during measurement')
        self.create(recovery_policy(self.name))
        restored_uid = self.create(recovery_cluster(self.name, self.source, status['backupId'], target))
        deadline = started + self.args.timeout
        while True:
            restored = self.required(barman.CLUSTER, self.name)
            require(restored['metadata']['uid'] == restored_uid, 'restore cluster replaced')
            if any(c['type'] == 'Ready' and c['status'] == 'True' for c in restored.get('status', {}).get('conditions', [])):
                break
            require(time.monotonic() < deadline, 'PITR did not become ready: ' + self.name + ' phase=' +
                    restored.get('status', {}).get('phase', 'unknown'))
            time.sleep(4)
        reader = self.primary(restored)
        require(reader != self.writer and not restored['spec'].get('plugins'), 'unsafe restore cluster identity or archiver')
        observed = self.sql(reader, f"""json_build_object('ledgers', {LEDGERS},
          'before', (SELECT encode(sha256(convert_to(to_jsonb(e)::text,'UTF8')), 'hex')
                      FROM platform.audit_events e WHERE id='{before['id']}'),
          'after', EXISTS (SELECT FROM platform.audit_events WHERE id='{after['id']}'))""")['value']
        require(observed['before'] == before['sha256'] and not observed['after'], 'PITR marker inclusion/exclusion failed')
        require(observed['ledgers'] == expected, 'PITR audit or Credits ledger count/SHA-256 differs')
        # This is the measured age of the proven point at simulated loss, not
        # a claim that the most recent archived WAL could lose that much data.
        print('PITR verified ' + json.dumps({'targetTime': target, 'incidentTime': incident,
              'backupID': status['backupId'], 'sourceUID': uid, 'restoredUID': restored_uid,
              'beforePresent': True, 'afterPresent': False, **expected,
              'rpoUpperBoundSeconds': round((timestamp(incident) - timestamp(target)).total_seconds(), 3),
              'afterEventToArchiveSeconds': round((timestamp(incident) - timestamp(after['at'])).total_seconds(), 3),
              'rtoToVerifiedSeconds': round(time.monotonic() - started, 3)}, sort_keys=True))

    def job(self, namespace, prefix, containers, volumes, init=None, selector=None):
        name = prefix + '-' + self.id
        pod = {'restartPolicy': 'Never', 'automountServiceAccountToken': False, 'enableServiceLinks': False,
               'securityContext': {'runAsUser': 0, 'runAsGroup': 0, 'seccompProfile': {'type': 'RuntimeDefault'}},
               'containers': containers, 'volumes': volumes}
        if selector:
            pod['nodeSelector'] = selector
        if init:
            pod['initContainers'] = [init]
        if namespace == NS:
            pod['imagePullSecrets'] = [{'name': 'harbor-pull'}]
        if namespace.startswith(NS + '-p-'):
            pod.update({'runtimeClassName': 'labweaver-user', 'hostUsers': False, 'priorityClassName': 'lw-user'})
        uid = self.create({'apiVersion': 'batch/v1', 'kind': 'Job', 'metadata': {'namespace': namespace, 'name': name},
                           'spec': {'activeDeadlineSeconds': self.args.timeout, 'backoffLimit': 0, 'ttlSecondsAfterFinished': 3600,
                                    'template': {'metadata': {'labels': {LABEL: self.id}}, 'spec': pod}}})
        deadline = time.monotonic() + self.args.timeout + 30
        while True:
            obj = self.required('job', name, namespace)
            require(obj['metadata']['uid'] == uid, 'restore Job replaced')
            status = obj.get('status', {})
            if status.get('succeeded'):
                break
            require(not status.get('failed') and time.monotonic() < deadline, 'restore Job failed or timed out: ' + name)
            time.sleep(3)
        logs = self.kubectl('logs', '-n', namespace, 'job/' + name, '-c', 'verify').splitlines()
        require(logs and logs[-1].startswith(b'LW_RESULT '), 'no verification output from ' + name)
        return json.loads(logs[-1][10:])

    @staticmethod
    def container(name, image, command, mounts, env=()):
        caps = ['DAC_OVERRIDE', 'CHOWN', 'FOWNER'] if name == 'restic' else ['DAC_OVERRIDE']
        return {'name': name, 'image': image, 'command': command, 'env': env,
                'securityContext': {'allowPrivilegeEscalation': False, 'readOnlyRootFilesystem': True,
                                    'capabilities': {'drop': ['ALL'], 'add': caps}},
                'resources': {'requests': {'cpu': '50m', 'memory': '128Mi', 'ephemeral-storage': '256Mi'},
                              'limits': {'cpu': '1', 'memory': '1Gi'}}, 'volumeMounts': mounts}

    def verifier(self, script, path='/restore'):
        return self.container('verify', self.python_image, ['python3', '-I', '-c', script],
                              [{'name': 'data', 'mountPath': path, 'readOnly': True}])

    def restore_files(self, prefix, path, tag, verify, repository=None, selector=None):
        namespace = NS if repository else BACKUP_NS
        secret = 'lw-restic-recovery' if repository else 'lw-backup-restic'
        volumes = [{'name': 'data', 'emptyDir': {}}, {'name': 'tmp', 'emptyDir': {}}]
        mounts = [{'name': 'data', 'mountPath': '/restore'}, {'name': 'tmp', 'mountPath': '/tmp'}]
        env = [{'name': 'RESTIC_CACHE_DIR', 'value': '/tmp/cache'},
               {'name': 'RESTIC_REPOSITORY', 'value': repository or 'local:/repo'},
               {'name': 'RESTIC_PASSWORD', 'valueFrom': {'secretKeyRef': {'name': secret, 'key': 'password'}}}]
        if repository:
            env.extend([{'name': var, 'valueFrom': {'secretKeyRef': {'name': secret, 'key': key}}}
                        for var, key in [('AWS_ACCESS_KEY_ID', 'access-key'), ('AWS_SECRET_ACCESS_KEY', 'secret-key')]])
            env += [{'name': 'SSL_CERT_FILE', 'value': '/ca/ca.crt'}, {'name': 'AWS_DEFAULT_REGION', 'value': 'us-east-1'}]
            volumes.append({'name': 'ca', 'secret': {'secretName': secret, 'items': [{'key': 'ca.crt', 'path': 'ca.crt'}]}})
            mounts.append({'name': 'ca', 'mountPath': '/ca', 'readOnly': True})
        else:
            volumes.append({'name': 'repo', 'persistentVolumeClaim': {'claimName': 'backup-repo', 'readOnly': True}})
            mounts.append({'name': 'repo', 'mountPath': '/repo', 'readOnly': True})
        init = self.container('restic', self.lock['platform_container_images']['restic'],
                              ['restic', 'restore', 'latest', '--no-lock', '--verify', '--quiet', '--target', '/restore',
                               '--path', path, '--tag', tag], mounts, env)
        return self.job(namespace, prefix, [self.verifier(verify)], volumes, init, selector)

    def platform(self):
        repo = self.required('pvc', 'backup-repo', BACKUP_NS)
        require(repo['status']['phase'] == 'Bound', 'backup repository is not bound')
        cron = self.required('cronjob', 'lw-backup-daily', BACKUP_NS)
        selector = cron['spec']['jobTemplate']['spec']['template']['spec']['nodeSelector']
        result = self.restore_files('lw-platform', '/nfs-data', 'scope=platform', tree_hash('/restore/nfs-data'), selector=selector)
        require(result['files'] > 0, 'platform snapshot has no files')
        print('platform restic verified ' + json.dumps(result))

    def headscale(self):
        result = self.restore_files('lw-headscale', '/backup', 'scope=headscale', HEADSCALE_CHECK,
                                    repository=restic_repository('headscale/test'))
        require(result['integrity'] == 'ok' and result['tables'] > 0, 'invalid Headscale SQLite snapshot')
        print('Headscale SQLite and key manifest verified ' + json.dumps(result))
        print('MANUAL: verify device reconnection against a separately isolated restored test Headscale server.')

    def volume(self):
        project, resource = self.args.project, self.args.resource
        namespace = NS + '-p-' + project.hex
        labels = {'labweaver.io/stage': 'test', 'labweaver.io/project-id': str(project)}
        require(labels.items() <= self.required('namespace', namespace, None)['metadata']['labels'].items(),
                'project namespace ownership mismatch')
        labels['labweaver.io/resource-id'] = str(resource)
        cron = self.required('cronjob', 'backup-' + resource.hex[:8], namespace)
        require(labels.items() <= cron['metadata']['labels'].items(), 'Volume backup ownership mismatch')
        pod = cron['spec']['jobTemplate']['spec']['template']['spec']
        claim = next((v['persistentVolumeClaim'] for v in pod['volumes'] if v['name'] == 'data'), None)
        require(claim and claim.get('readOnly'), 'backup is not a read-only Volume consumer')
        pvc = self.required('pvc', claim['claimName'], namespace)
        require(labels.items() <= pvc['metadata']['labels'].items() and pvc['status']['phase'] == 'Bound'
                and pvc['metadata']['labels'].get('labweaver.io/volume-backing') == 'local', 'wrong Volume claim or backing')
        source = self.job(namespace, 'lw-source', [self.verifier(tree_hash('/data'), '/data')],
                          [{'name': 'data', 'persistentVolumeClaim': {'claimName': claim['claimName'], 'readOnly': True}}],
                          selector=pod['nodeSelector'])
        require(self.required('pvc', claim['claimName'], namespace)['metadata']['uid'] == pvc['metadata']['uid'],
                'source Volume changed during verification')
        restored = self.restore_files('lw-volume', '/data', 'resource=' + str(resource), tree_hash('/restore/data'),
                                      repository=restic_repository('projects/' + project.hex + '/' + resource.hex))
        require(source['files'] > 0 and source == restored, 'empty or mismatching Volume; quiesce before backup and comparison')
        print('Volume restic verified ' + json.dumps(restored))


def restic_repository(path):
    return 's3:https://minio.' + NS + '.svc:9000/' + BACKUP_STORE['bucket'] + '/' + path


def tree_hash(path):
    # NUL-delimited names handle whitespace/newlines. Do not follow symlinks
    # into the verifier's filesystem, or open sockets/FIFOs as regular files.
    return HASH_FILE + 'root = ' + repr(path) + '\n' + r'''
import json, os, stat
h = hashlib.sha256()
result = {'files': 0, 'bytes': 0}
def visit(path):
    for name in sorted(os.listdir(path)):
        item = os.path.join(path, name)
        info = os.lstat(item)
        h.update(os.fsencode(os.path.relpath(item, root)) + b'\0')
        if stat.S_ISDIR(info.st_mode):
            h.update(b'd')
            visit(item)
        elif stat.S_ISLNK(info.st_mode):
            h.update(b'l' + os.fsencode(os.readlink(item)) + b'\0')
        elif stat.S_ISREG(info.st_mode):
            h.update(b'f' + file_digest(item).digest())
            result['files'] += 1
            result['bytes'] += info.st_size
        else:
            h.update(b's' + str(stat.S_IFMT(info.st_mode)).encode() + b'\0')
if not stat.S_ISDIR(os.lstat(root).st_mode):
    raise RuntimeError('missing restored tree')
visit(root)
result['manifest'] = h.hexdigest()
print('LW_RESULT ' + json.dumps(result))
'''


HEADSCALE_CHECK = HASH_FILE + '''
import json, pathlib, sqlite3
root = pathlib.Path('/restore/backup')
manifest = json.loads((root / 'manifest.json').read_text())
for name in ('db.sqlite', 'noise_private.key', 'derp_server_private.key'):
    path = root / name
    if path.is_symlink() or not path.is_file() or not path.stat().st_size:
        raise RuntimeError('missing restored Headscale state')
    if file_digest(path).hexdigest() != manifest[name]:
        raise RuntimeError('Headscale manifest mismatch')
db = sqlite3.connect('file:/restore/backup/db.sqlite?mode=ro&immutable=1', uri=True)
tables = {row[0] for row in db.execute("SELECT name FROM sqlite_master WHERE type='table'")}
if not {'nodes', 'users'}.issubset(tables) or db.execute('PRAGMA integrity_check').fetchall() != [('ok',)]:
    raise RuntimeError('invalid Headscale database')
print('LW_RESULT ' + json.dumps({'integrity': 'ok', 'tables': len(tables), 'sha256': manifest['db.sqlite']}))
'''


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--stage', required=True, choices=['test'])
    parser.add_argument('--scope', choices=['all', 'database', 'platform', 'headscale', 'volume'], default='all',
                        help='all and volume require --project and --resource for a quiescent test Volume')
    parser.add_argument('--kubeconfig')
    parser.add_argument('--project', type=uuid.UUID)
    parser.add_argument('--resource', type=uuid.UUID)
    parser.add_argument('--marker-kind', help='require this audit kind on both sides (e.g. auth.login for two real test logins)')
    parser.add_argument('--timeout', type=int, default=900, help='seconds per marker, WAL, recovery or Job')
    args = parser.parse_args()
    if args.timeout <= 0:
        parser.error('--timeout must be positive')
    if args.marker_kind is not None and not re.fullmatch('[a-z][a-z0-9_.]{0,63}', args.marker_kind):
        parser.error('invalid audit event kind')
    if (args.scope in ('volume', 'all')) != bool(args.project and args.resource) or bool(args.project) != bool(args.resource):
        parser.error('all and volume require --project and --resource; omit both for other scopes')
    drill = Drill(args)
    signal.signal(signal.SIGTERM, signal.default_int_handler)
    try:
        try:
            drill.run()
        finally:
            drill.cleanup()
    except (RuntimeError, ValueError, KeyError, KeyboardInterrupt) as error:
        print('FAIL: ' + (str(error) if isinstance(error, RuntimeError) else type(error).__name__), file=sys.stderr)
        return 1
    if args.scope in ('all', 'headscale'):
        print('Automated restore checks completed; device reconnection remains unverified.', file=sys.stderr)
        return 1
    print('Verified backup restore scope=' + args.scope + '; temporary objects removed.')
    return 0


if __name__ == '__main__':
    sys.exit(main())
