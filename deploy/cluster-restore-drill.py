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
from cluster_backup import HASH_FILE, NFS_SHARE_PATH, test_session  # noqa: E402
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
    # Python 3.10 fromisoformat accepts only 3- or 6-digit fractions; pad or
    # truncate to microseconds, as cluster_headscale_drill already does for
    # over-long fractions. fromisoformat keeps strict ISO validation.
    normalized = re.sub(r'\.(\d+)', lambda m: '.' + m.group(1).ljust(6, '0')[:6], value, count=1)
    return datetime.fromisoformat(normalized.replace('Z', '+00:00'))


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
                self.headscale(cron)
            if self.args.resource:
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

    def job(self, namespace, prefix, containers, volumes, init=None, selector=None, labels=None):
        name = prefix + '-' + self.id
        pod = {'restartPolicy': 'Never', 'automountServiceAccountToken': False, 'enableServiceLinks': False,
               'securityContext': {'runAsUser': 0, 'runAsGroup': 0, 'seccompProfile': {'type': 'RuntimeDefault'}},
               'containers': containers, 'volumes': volumes}
        if selector:
            pod['nodeSelector'] = selector
        if init:
            pod['initContainers'] = init
        if namespace == NS:
            pod['imagePullSecrets'] = [{'name': 'harbor-pull'}]
        if namespace.startswith(NS + '-p-'):
            pod.update({'runtimeClassName': 'labweaver-user', 'hostUsers': False, 'priorityClassName': 'lw-user'})
        uid = self.create({'apiVersion': 'batch/v1', 'kind': 'Job', 'metadata': {'namespace': namespace, 'name': name},
                           'spec': {'activeDeadlineSeconds': self.args.timeout, 'backoffLimit': 0, 'ttlSecondsAfterFinished': 3600,
                                    'template': {'metadata': {'labels': {LABEL: self.id, **(labels or {})}}, 'spec': pod}}})
        deadline = time.monotonic() + self.args.timeout + 30
        while True:
            obj = self.required('job', name, namespace)
            require(obj['metadata']['uid'] == uid, 'restore Job replaced')
            status = obj.get('status', {})
            if status.get('succeeded'):
                break
            if status.get('failed') or time.monotonic() >= deadline:
                pods = json.loads(self.kubectl('get', 'pods', '-n', namespace, '-l', 'job-name=' + name, '-o', 'json'))
                failures = []
                for item in pods['items']:
                    pod_status = item.get('status', {})
                    for state in pod_status.get('initContainerStatuses', []) + pod_status.get('containerStatuses', []):
                        reason = state['state'].get('waiting', {}).get('reason') or state['state'].get('terminated', {}).get('reason')
                        if reason and reason != 'Completed':
                            failures.append(state['name'] + ':' + reason)
                            if reason == 'Error' and state['name'] in ('restic', 'session', 'verify'):
                                logs = self.kubectl('logs', '-n', namespace, item['metadata']['name'],
                                                    '-c', state['name'], '--tail=12').lower()
                                failures.extend(code for code in ('access denied', 'forbidden', 'no space left', 'permission denied',
                                                                   'sts http 403', 'sts http 400', 'marker hash mismatch',
                                                                   'no such host', 'not found', 'timed out', 'certificate',
                                                                   'already initialized', 'already exists', 'no matching snapshot',
                                                                   'unknown flag', 'connection refused') if code.encode() in logs)
                raise RuntimeError('restore Job failed or timed out: ' + name + ' ' + ', '.join(failures))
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

    def volume_claim(self, resource, uid, backing):
        project = self.args.project
        namespace = NS + '-p-' + project.hex
        labels = {'labweaver.io/stage': 'test', 'labweaver.io/project-id': str(project)}
        require(labels.items() <= self.required('namespace', namespace, None)['metadata']['labels'].items(),
                'project namespace ownership mismatch')
        labels.update({'labweaver.io/resource-id': str(resource), 'labweaver.io/volume-backing': backing})
        name = 'r-' + resource.hex
        pvc = self.required('pvc', name, namespace)
        storage = 'lw-rawfile' if backing == 'local' else 'lw-nfs-data'
        require(labels.items() <= pvc['metadata']['labels'].items() and pvc['metadata']['uid'] == str(uid)
                and pvc['status']['phase'] == 'Bound' and pvc['spec']['storageClassName'] == storage
                and pvc['spec']['volumeName'] == 'pvc-' + str(uid), 'test Volume identity or binding mismatch')
        pv = self.required('pv', pvc['spec']['volumeName'], None)
        binding = pv['spec']['claimRef']
        require(binding['namespace'] == namespace and binding['name'] == name and binding['uid'] == str(uid)
                and pv['status']['phase'] == 'Bound' and pv['spec']['storageClassName'] == storage,
                'PV is not bound to the selected test claim')
        pods = json.loads(self.kubectl('get', 'pods', '-n', namespace, '-o', 'json'))['items']
        require(not any(v.get('persistentVolumeClaim', {}).get('claimName') == name
                        for p in pods if p['status']['phase'] not in ('Succeeded', 'Failed')
                        for v in p['spec']['volumes']), 'test Volume still has consumers; quiesce it first')
        return namespace, pvc, pv

    def platform(self):
        # --path selects the snapshot, not the restored files. A root restore
        # would cross tenancy boundaries. Derive the ONLY restore subtree from
        # the CSI binding; never take an operator-provided filesystem path.
        resource, uid = self.args.nfs_resource, self.args.nfs_claim_uid
        namespace, pvc, pv = self.volume_claim(resource, uid, 'network')
        cron = self.required('cronjob', 'lw-backup-daily', BACKUP_NS)
        template = cron['spec']['jobTemplate']['spec']['template']['spec']
        share = next(v['nfs'] for v in template['volumes'] if v['name'] == 'nfs-data')
        csi = pv['spec']['csi']
        attrs = csi['volumeAttributes']
        directory = 'pvc-' + str(uid)
        require(share['readOnly'] and share['path'] == NFS_SHARE_PATH and csi['driver'] == 'nfs.csi.k8s.io'
                and attrs['server'] == share['server'] and attrs['share'] == share['path']
                and attrs['subdir'] == attrs['csi.storage.k8s.io/pv/name'] == directory
                and attrs['csi.storage.k8s.io/pvc/name'] == pvc['metadata']['name']
                and attrs['csi.storage.k8s.io/pvc/namespace'] == namespace
                and csi['volumeHandle'] == '#'.join((share['server'], NFS_SHARE_PATH.lstrip('/'), directory, '', '')),
                'refusing ambiguous NFS path or claim outside the test project')
        require(self.required('pvc', 'backup-repo', BACKUP_NS)['status']['phase'] == 'Bound'
                and not cron.get('status', {}).get('active'), 'platform repository not available for a read-only restore')
        volumes = [{'name': 'repo', 'persistentVolumeClaim': {'claimName': 'backup-repo', 'readOnly': True}},
                   {'name': 'data', 'emptyDir': {}}, {'name': 'tmp', 'emptyDir': {}}]
        mounts = [{'name': 'repo', 'mountPath': '/repo', 'readOnly': True},
                  {'name': 'data', 'mountPath': '/restore'}, {'name': 'tmp', 'mountPath': '/tmp'}]
        env = [{'name': 'RESTIC_REPOSITORY', 'value': 'local:/repo'}, {'name': 'RESTIC_CACHE_DIR', 'value': '/tmp/cache'},
               {'name': 'RESTIC_PASSWORD', 'valueFrom': {'secretKeyRef': {'name': 'lw-backup-restic', 'key': 'password'}}}]
        restore = self.container('restic', self.lock['platform_container_images']['restic'],
                                 ['restic', 'restore', 'latest:/nfs-data/' + directory, '--no-lock', '--verify',
                                  '--quiet', '--target', '/restore', '--path', '/nfs-data', '--tag', 'scope=platform'], mounts, env)
        result = self.job(BACKUP_NS, 'lw-platform', [self.verifier(tree_hash('/restore'))], volumes,
                          [restore], template['nodeSelector'])
        self.volume_claim(resource, uid, 'network')
        require(result['files'] > 0, 'test NFS Volume snapshot has no files')
        print('test NFS claim uid=' + str(uid) + ' verified ' + json.dumps(result))

    def headscale(self, cron):
        from cluster_headscale_drill import HeadscaleDrill
        HeadscaleDrill(self, cron).run()

    def volume(self):
        project, resource, uid = self.args.project, self.args.resource, self.args.claim_uid
        namespace, pvc, pv = self.volume_claim(resource, uid, 'local')
        require(pv['spec']['csi']['driver'] == 'rawfile.csi.openebs.io', 'unexpected local driver')
        labels = {'labweaver.io/stage': 'test', 'labweaver.io/project-id': str(project),
                  'labweaver.io/resource-id': str(resource), 'labweaver.io/backup': 'true'}
        cron = self.required('cronjob', 'backup-' + resource.hex[:8], namespace)
        require(labels.items() <= cron['metadata']['labels'].items() and not cron.get('status', {}).get('active'),
                'Volume backup active or ownership mismatch')
        pod = cron['spec']['jobTemplate']['spec']['template']['spec']
        prefix = 'projects/' + project.hex + '/' + resource.hex
        repository = restic_repository(prefix)
        claim = next(v['persistentVolumeClaim'] for v in pod['volumes'] if v['name'] == 'data')
        require(claim.get('readOnly') and claim['claimName'] == pvc['metadata']['name']
                and pod['nodeSelector']['kubernetes.io/hostname'] == pvc['metadata']['annotations']['volume.kubernetes.io/selected-node']
                and any(e['name'] == 'RESTIC_REPOSITORY' and e.get('value') == repository
                        for e in pod['containers'][0]['env']), 'wrong backup claim, placement, or repository')
        if self.args.capture:
            require(pvc['metadata']['labels'].get('labweaver.io/owner-id') == str(project)
                    and pvc['metadata']['labels'].get('labweaver.io/owner-service') == 'project'
                    and not cron.get('status', {}).get('lastScheduleTime'),
                    'one-off capture requires a new project-owned test Volume')
        source = self.job(namespace, 'lw-source', [self.verifier(tree_hash('/data', self.args.marker_sha256), '/data')],
                          [{'name': 'data', 'persistentVolumeClaim': claim}], selector=pod['nodeSelector'])
        require(source['files'] > 0, 'empty test Volume')
        self.volume_claim(resource, uid, 'local')
        if self.args.capture:
            self.local_restic(namespace, prefix, labels, pod['nodeSelector'], claim)
            self.volume_claim(resource, uid, 'local')
        restored = self.local_restic(namespace, prefix, labels, pod['nodeSelector'], None)
        self.volume_claim(resource, uid, 'local')
        require(source == restored, 'restored Volume does not match the quiescent source')
        print('test Volume PVC uid=' + str(uid) + ' PV uid=' + pv['metadata']['uid'] + ' verified ' + json.dumps(restored))

    def local_restic(self, namespace, prefix, labels, selector, claim):
        # Each operation gets a separate in-memory session. Only the capture
        # Job sees the source PVC. Restore has no write or delete permission.
        capture = claim is not None
        ref = lambda key: {'secretKeyRef': {'name': 'lw-backup-restic', 'key': key}}
        volumes = [{'name': 'session', 'emptyDir': {'medium': 'Memory', 'sizeLimit': '1Mi'}},
                   {'name': 'tmp', 'emptyDir': {}}, {'name': 'ca', 'configMap': {'name': 'lw-backup-ca'}},
                   {'name': 'data', **({'persistentVolumeClaim': claim} if capture else {'emptyDir': {}})}]
        session = self.container('session', self.python_image,
                                 ['python3', '-I', '-c', test_session(prefix, create=capture)],
                                 mounts=[{'name': 'session', 'mountPath': '/session'},
                                         {'name': 'ca', 'mountPath': '/ca', 'readOnly': True}],
                                 env=[{'name': 'BUCKET', 'value': BACKUP_STORE['bucket']},
                                      {'name': 'ACCESS', 'valueFrom': ref('access-key')},
                                      {'name': 'SECRET', 'valueFrom': ref('secret-key')}])
        mounts = [{'name': 'session', 'mountPath': '/session', 'readOnly': True}, {'name': 'tmp', 'mountPath': '/tmp'},
                  {'name': 'ca', 'mountPath': '/ca', 'readOnly': True},
                  {'name': 'data', 'mountPath': '/data' if capture else '/restore', 'readOnly': capture}]
        env = [{'name': 'RESTIC_REPOSITORY', 'value': restic_repository(prefix)},
               {'name': 'RESTIC_PASSWORD', 'valueFrom': ref('password')}, {'name': 'AWS_DEFAULT_REGION', 'value': 'us-east-1'},
               {'name': 'SSL_CERT_FILE', 'value': '/ca/ca.crt'}, {'name': 'RESTIC_CACHE_DIR', 'value': '/tmp/cache'}]
        filters = ['--host', str(self.args.project), '--tag', 'resource=' + str(self.args.resource)]
        image = self.lock['platform_container_images']['restic']
        if capture:
            # init is create-only: a pre-existing repository is never modified.
            command = 'set -eu; . /session/env; restic init --quiet; restic backup /data --json \"$@\" > /tmp/report'
            backup = self.container('restic', image, ['sh', '-ec', command, 'capture', *filters], mounts, env)
            report = self.container('verify', self.python_image, ['python3', '-I', '-c',
                'import json; report=json.loads(open(\"/tmp/report\").read().splitlines()[-1]); '
                'print(\"LW_RESULT \" + json.dumps({\"snapshot\":report[\"snapshot_id\"]}))'],
                [{'name': 'tmp', 'mountPath': '/tmp', 'readOnly': True}])
            result = self.job(namespace, 'lw-capture', [report], volumes, [session, backup], selector, labels)
            require(re.fullmatch('[a-f0-9]{64}', result['snapshot']), 'missing captured snapshot ID')
            print('encrypted local snapshot=' + result['snapshot'], flush=True)
            self.snapshot = result['snapshot']
            return
        target = self.snapshot if self.args.capture else 'latest'
        restore = self.container('restic', image, ['sh', '-ec', '. /session/env; exec restic restore \"$@\"',
                                  'restore', target, '--no-lock', '--verify', '--quiet', '--target', '/restore',
                                  '--path', '/data', *filters], mounts, env)
        return self.job(namespace, 'lw-volume', [self.verifier(tree_hash('/restore/data', self.args.marker_sha256))],
                        volumes, [session, restore], selector, labels)


def restic_repository(path):
    return 's3:https://minio.' + NS + '.svc:9000/' + BACKUP_STORE['bucket'] + '/' + path


def tree_hash(path, expected=None):
    # NUL-delimited names handle whitespace/newlines. Do not follow symlinks
    # into the verifier's filesystem, or open sockets/FIFOs as regular files.
    return HASH_FILE + 'root = ' + repr(path) + '\nexpected = ' + repr(expected) + '\n' + r'''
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
            digest = file_digest(item)
            h.update(b'f' + digest.digest())
            if expected and path == root and name == 'lw-restore-marker.txt':
                result['markerSha256'] = digest.hexdigest()
            result['files'] += 1
            result['bytes'] += info.st_size
        else:
            h.update(b's' + str(stat.S_IFMT(info.st_mode)).encode() + b'\0')
if not stat.S_ISDIR(os.lstat(root).st_mode):
    raise RuntimeError('missing restored tree')
visit(root)
if expected and result.get('markerSha256') != expected:
    raise RuntimeError('test marker hash mismatch')
result['manifest'] = h.hexdigest()
print('LW_RESULT ' + json.dumps(result))
'''


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--stage', required=True, choices=['test'])
    parser.add_argument('--scope', choices=['all', 'database', 'platform', 'headscale', 'volume'], default='all',
                        help='volume and platform require an explicit quiescent test claim; all requires both')
    parser.add_argument('--kubeconfig')
    parser.add_argument('--project', type=uuid.UUID)
    parser.add_argument('--resource', type=uuid.UUID)
    parser.add_argument('--claim-uid', type=uuid.UUID, help='observed local claim UID')
    parser.add_argument('--nfs-resource', type=uuid.UUID)
    parser.add_argument('--nfs-claim-uid', type=uuid.UUID, help='observed network claim UID')
    parser.add_argument('--marker-sha256', help='expected SHA-256 of /data/lw-restore-marker.txt')
    parser.add_argument('--capture', action='store_true', help='initialize a NEW local test repo and take one backup, no prune')
    parser.add_argument('--marker-kind', help='require this audit kind on both sides (e.g. auth.login for two real test logins)')
    parser.add_argument('--timeout', type=int, default=900, help='seconds per marker, WAL, recovery or Job')
    args = parser.parse_args()
    if args.timeout <= 0:
        parser.error('--timeout must be positive')
    if args.marker_kind is not None and not re.fullmatch('[a-z][a-z0-9_.]{0,63}', args.marker_kind):
        parser.error('invalid audit event kind')
    local = args.scope in ('volume', 'all')
    nfs = args.scope in ('platform', 'all')
    if bool(args.project) != (local or nfs) or bool(args.resource) != local or bool(args.claim_uid) != local:
        parser.error('volume requires --project --resource --claim-uid; platform requires --project')
    if bool(args.nfs_resource) != nfs or bool(args.nfs_claim_uid) != nfs:
        parser.error('platform and all require --nfs-resource and --nfs-claim-uid')
    if args.marker_sha256 and (not local or not re.fullmatch('[0-9a-f]{64}', args.marker_sha256)):
        parser.error('marker must be a SHA-256 digest for a local test Volume')
    if args.capture and (args.scope != 'volume' or not args.marker_sha256):
        parser.error('capture requires --scope volume and --marker-sha256')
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
    print('Verified backup restore scope=' + args.scope + '; temporary objects removed.')
    return 0


if __name__ == '__main__':
    sys.exit(main())
