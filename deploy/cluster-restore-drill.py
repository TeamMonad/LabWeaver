#!/usr/bin/env python3
"""M12 backup recovery drill.

Restores the platform restic repository (daily full backup of the NFS data
share) into a throwaway directory, restores a logical PostgreSQL copy into a
scratch database inside the test CNPG cluster, restores the Headscale SQLite
snapshot and runs SQLite's integrity check, then compares the audit and Credits
ledger row counts between the live and the restored database.

Only the test stage may be drilled. Nothing is written outside `lw-test`
(temporary Secret, scratch database, restore Jobs) and the `lw-backup`
namespace (read-only mount of the backup repository). There is no prod path:
`--stage prod` exits before touching the cluster.

The CNPG/Barman point-in-time path is reported as a manual check when no
ObjectStore/Backup resources exist: a logical `pg_dump` restore proves the
database schema and ledger counts, not continuous archiving. Likewise, Headscale
device connectivity after the restore needs a real device and is printed as a
manual check. A drill that only verified what it could automate exits non-zero,
with the outstanding manual items listed; it never reports a pass it did not
observe.
"""
import argparse
import json
import subprocess
import sys
import time
import uuid
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from cluster_site import BACKUP_STORE  # noqa: E402

STAGES = ('dev', 'test', 'prod')
NAMESPACE = 'lw-test'
BACKUP_NAMESPACE = 'lw-backup'
RESTIC_SECRET = 'lw-backup-restic'
FIELD_MANAGER = 'labweaver-restore-drill'


def fail(message):
    print('FAIL: ' + message, file=sys.stderr)
    return 1


def main():
    parser = argparse.ArgumentParser(description='Restore LabWeaver backups into lw-test and verify them.')
    parser.add_argument('--stage', required=True, choices=STAGES, help='deployment stage; only test is accepted')
    parser.add_argument('--kubeconfig', default=None, help='kubeconfig path (defaults to $KUBECONFIG or ~/.kube/config)')
    parser.add_argument('--project', default=None, help='project id of an optional Volume backup comparison')
    parser.add_argument('--resource', default=None, help='Volume resource id paired with --project')
    parser.add_argument('--keep', action='store_true', help='keep the restore Jobs and the scratch database for inspection')
    parser.add_argument('--timeout', type=int, default=900, help='seconds to wait for each restore Job')
    args = parser.parse_args()
    # Hard stop before any cluster access: the drill only ever restores into the
    # test stage. prod and dev are refused even though they share a cluster.
    if args.stage != 'test':
        parser.error('restore drills only run against the test stage (lw-test); --stage ' + args.stage + ' is refused')
    if bool(args.project) != bool(args.resource):
        parser.error('--project and --resource must be provided together')

    drill = Drill(args)
    try:
        return drill.run()
    finally:
        drill.cleanup()


class Drill:
    def __init__(self, args):
        self.args = args
        self.kubectl_base = ['kubectl']
        if args.kubeconfig:
            self.kubectl_base += ['--kubeconfig', args.kubeconfig]
        self.suffix = str(int(time.time()))
        self.manual = []
        self.failures = []
        self.created_jobs = []
        self.temp_secret = 'lw-restore-drill-' + self.suffix
        self.volume_secret = 'lw-restore-drill-volume-' + self.suffix
        self.scratch_database = 'lw_restore_drill_' + self.suffix
        self.primary = None
        self.keep = args.keep

    # ---- command helpers -------------------------------------------------
    def kubectl(self, *argv, data=None, check=True):
        completed = subprocess.run(
            [*self.kubectl_base, *argv],
            input=data,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
        )
        if check and completed.returncode:
            raise RuntimeError(
                'kubectl ' + ' '.join(argv) + ' failed: ' + completed.stderr.decode(errors='replace').strip()
            )
        return completed

    def apply(self, obj):
        self.kubectl('apply', '--server-side', '--field-manager=' + FIELD_MANAGER, '-f', '-', data=json.dumps(obj).encode())

    def get_json(self, *argv):
        return json.loads(self.kubectl(*argv, '-o', 'json').stdout)

    def secret_data(self, name, namespace):
        secret = self.get_json('get', 'secret', name, '-n', namespace)
        return secret.get('data', {})

    def manual_check(self, message):
        self.manual.append(message)
        print('MANUAL: ' + message)

    def failure(self, message):
        self.failures.append(message)
        print('FAIL: ' + message, file=sys.stderr)

    # ---- entry -----------------------------------------------------------
    def run(self):
        print('Restore drill against ' + NAMESPACE + ' (repo bucket ' + BACKUP_STORE['bucket'] + ')')
        try:
            self.preflight()
            platform = self.restore_platform_files()
            self.check_platform(platform)
            database = self.restore_database()
            self.check_database(database)
            headscale = self.restore_headscale()
            self.check_headscale(headscale)
            if self.args.project:
                comparison = self.compare_project_volume(self.args.project, self.args.resource)
                self.check_project(comparison)
            self.check_barman_inventory()
        except RuntimeError as error:
            self.failure(str(error))
        if self.manual:
            print('\nOutstanding manual checks:')
            for item in self.manual:
                print('  - ' + item)
        if self.failures:
            print('\nDrill failed:')
            for item in self.failures:
                print('  - ' + item)
            return 1
        if self.manual:
            print('\nAutomated checks passed; the manual items above must still be confirmed.')
            return 1
        print('\nRestore drill passed.')
        return 0

    def preflight(self):
        for namespace in (NAMESPACE, BACKUP_NAMESPACE):
            self.kubectl('get', 'namespace', namespace)
        # The claim may still be Pending on a WaitForFirstConsumer class; the
        # restore Job must use the same node as the daily CronJob or it would
        # bind the repository to the wrong node.
        self.get_json('get', 'persistentvolumeclaim', 'backup-repo', '-n', BACKUP_NAMESPACE)
        cronjob = self.get_json('get', 'cronjob', 'lw-backup-daily', '-n', BACKUP_NAMESPACE)
        self.backup_node_selector = cronjob['spec']['jobTemplate']['spec']['template']['spec'].get('nodeSelector') or {}
        cluster = self.get_json('get', 'cluster.postgresql.cnpg.io', 'business-db', '-n', NAMESPACE)
        self.primary = cluster.get('status', {}).get('currentPrimary')
        if not self.primary:
            raise RuntimeError('the test CNPG cluster has no current primary')
        self.kubectl('get', 'secret', RESTIC_SECRET, '-n', BACKUP_NAMESPACE)

    # ---- platform file restore ------------------------------------------
    def restore_platform_files(self):
        name = 'lw-restore-drill-' + self.suffix
        script = '\n'.join((
            'set -eu',
            "count=$(restic snapshots --no-lock --json | grep -o '\"id\"' | wc -l)",
            '[ "$count" -gt 0 ] || { echo "LW_RESULT {\\"snapshots\\": 0}"; exit 3; }',
            'mkdir -p /restore',
            'restic restore latest --no-lock --target /restore',
            'files=$(find /restore -type f | wc -l)',
            "bytes=$(find /restore -type f -exec wc -c {} + | tail -n 1 | awk '{print $1}')",
            "manifest=$(cd /restore && find . -type f -exec sha256sum {} \\; | sort | sha256sum | awk '{print $1}')",
            'nfs=absent; [ -e /restore/nfs-data ] && nfs=present',
            "printf 'LW_RESULT {\"snapshots\": %s, \"files\": %s, \"bytes\": %s, \"manifest\": \"%s\", \"nfs_data\": \"%s\"}\\n' \"$count\" \"${files:-0}\" \"${bytes:-0}\" \"$manifest\" \"$nfs\"",
        ))
        job = self.job(
            name,
            BACKUP_NAMESPACE,
            [self.container('restic', self.images()['restic'], script, [
                {'name': 'RESTIC_REPOSITORY', 'value': 'local:/repo'},
                {'name': 'RESTIC_PASSWORD', 'valueFrom': {'secretKeyRef': {'name': RESTIC_SECRET, 'key': 'password'}}},
                {'name': 'RESTIC_CACHE_DIR', 'value': '/tmp/restic-cache'},
            ], [{'name': 'repo', 'mountPath': '/repo', 'readOnly': True}, {'name': 'restore', 'mountPath': '/restore'}, {'name': 'tmp', 'mountPath': '/tmp'}])],
            [{'name': 'repo', 'persistentVolumeClaim': {'claimName': 'backup-repo', 'readOnly': True}}, {'name': 'restore', 'emptyDir': {}}, {'name': 'tmp', 'emptyDir': {}}],
            node_selector=getattr(self, 'backup_node_selector', None),
        )
        self.run_job(job, BACKUP_NAMESPACE, name)
        return self.result_line(self.job_logs(name, BACKUP_NAMESPACE))

    def check_platform(self, result):
        if result.get('snapshots', 0) < 1:
            raise RuntimeError('the platform repository has no snapshots; run lw-backup-daily first')
        if result.get('files', 0) < 1:
            raise RuntimeError('the restored platform snapshot contains no files')
        if not result.get('manifest'):
            raise RuntimeError('the restored file manifest is empty')
        if result.get('nfs_data') != 'present':
            raise RuntimeError('the platform snapshot has no /nfs-data tree; the daily backup did not mount the NFS data share')
        print('platform files: {files} files, {bytes} bytes, manifest {manifest}, nfs-data {nfs_data}'.format(**result))

    # ---- PostgreSQL restore ---------------------------------------------
    def restore_database(self):
        source = self.database_counts('labweaver')
        print('source labweaver counts: audit={audit} credits={credits}'.format(**source))
        dump = self.kubectl('exec', '-n', NAMESPACE, self.primary, '--', 'pg_dump', '-Fc', '-d', 'labweaver').stdout
        if not dump:
            raise RuntimeError('pg_dump produced no bytes')
        # The test stage ships a migrated, sealed template database; copying it
        # is the same mechanism `template-open`/`template-seal` use for the
        # integration suites. The data-only restore then loads the live ledger.
        # If the template's partition window no longer covers the data, fall
        # back to a plain database plus the full dump (schema included).
        template_ready = self.kubectl(
            'exec', '-n', NAMESPACE, self.primary, '--', 'psql', '--no-psqlrc', '--tuples-only', '--no-align',
            '-d', 'postgres', '-c', "SELECT 1 FROM pg_database WHERE datname='lw_test_template' AND datistemplate",
        ).stdout.strip() == b'1'
        attempts = []
        if template_ready:
            attempts.append(('template', ' TEMPLATE lw_test_template', ['--data-only', '--no-owner', '--disable-triggers']))
        attempts.append(('full', '', ['--no-owner', '--no-privileges']))
        failures = []
        for method, suffix, options in attempts:
            self.kubectl('exec', '-n', NAMESPACE, self.primary, '--', 'psql', '--no-psqlrc', '--set=ON_ERROR_STOP=1', '-d', 'postgres', '-c', 'CREATE DATABASE "' + self.scratch_database + '"' + suffix)
            restored = self.kubectl(
                'exec', '-i', '-n', NAMESPACE, self.primary, '--', 'pg_restore', *options, '-d', self.scratch_database,
                data=dump, check=False,
            )
            if restored.returncode == 0:
                restored_counts = self.database_counts(self.scratch_database)
                print('restored {db} via {method} copy: audit={audit} credits={credits}'.format(db=self.scratch_database, method=method, **restored_counts))
                return {'source': source, 'restored': restored_counts}
            failures.append(method + ': ' + restored.stderr.decode(errors='replace').strip()[:1500])
            self.drop_scratch()
        raise RuntimeError('pg_restore failed; ' + ' | '.join(failures))

    def database_counts(self, database):
        statement = (
            "SELECT json_build_object("
            "'audit', (SELECT count(*) FROM platform.audit_events),"
            "'credits', (SELECT count(*) FROM resource.credit_entries))"
        )
        completed = self.kubectl(
            'exec', '-n', NAMESPACE, self.primary, '--', 'psql', '--no-psqlrc', '--set=ON_ERROR_STOP=1',
            '--tuples-only', '--no-align', '-d', database, '-c', statement,
        )
        return json.loads(completed.stdout)

    def check_database(self, result):
        for key, label in (('audit', 'audit_events'), ('credits', 'credit_entries')):
            if result['source'][key] != result['restored'][key]:
                raise RuntimeError(
                    'restored ' + label + ' count differs: source=' + str(result['source'][key])
                    + ' restored=' + str(result['restored'][key])
                )
        print('database restore matches the source audit and Credits ledger counts')

    # ---- Headscale SQLite -------------------------------------------------
    def restore_headscale(self):
        name = 'lw-headscale-restore-' + self.suffix
        repository = 's3:https://minio.' + NAMESPACE + '.svc:9000/' + BACKUP_STORE['bucket'] + '/headscale/test'
        restic_script = '\n'.join((
            'set -eu',
            "count=$(restic snapshots --no-lock --json | grep -o '\"id\"' | wc -l)",
            '[ "$count" -gt 0 ] || { echo \'LW_RESULT {"snapshots": 0}\'; exit 3; }',
            'mkdir -p /restore',
            'restic restore latest --no-lock --target /restore',
        ))
        check_script = '\n'.join((
            'import json, os, shutil, sqlite3',
            "path = '/restore/backup/db.sqlite'",
            "assert os.path.exists(path), 'restored Headscale database is missing'",
            "copy = '/tmp/headscale.sqlite'",
            "shutil.copyfile(path, copy)",
            "db = sqlite3.connect(copy)",
            "result = {'integrity': db.execute('PRAGMA integrity_check').fetchone()[0], 'tables': db.execute(\"SELECT count(*) FROM sqlite_master WHERE type='table'\").fetchone()[0]}",
            "print('LW_RESULT ' + json.dumps(result))",
        ))
        job = self.job(
            name,
            NAMESPACE,
            [self.container('python', self.images()['pi_base'], None, [], [{'name': 'restore', 'mountPath': '/restore', 'readOnly': True}, {'name': 'tmp', 'mountPath': '/tmp'}], command=['python3', '-c', check_script])],
            [{'name': 'restore', 'emptyDir': {}}, {'name': 'tmp', 'emptyDir': {}}],
            init=[self.container('restic', self.images()['restic'], restic_script, [
                {'name': 'RESTIC_REPOSITORY', 'value': repository},
                {'name': 'RESTIC_PASSWORD', 'valueFrom': {'secretKeyRef': {'name': self.temp_secret, 'key': 'password'}}},
                {'name': 'AWS_ACCESS_KEY_ID', 'valueFrom': {'secretKeyRef': {'name': self.temp_secret, 'key': 'access-key'}}},
                {'name': 'AWS_SECRET_ACCESS_KEY', 'valueFrom': {'secretKeyRef': {'name': self.temp_secret, 'key': 'secret-key'}}},
                {'name': 'SSL_CERT_FILE', 'value': '/etc/labweaver/ca.crt'},
                {'name': 'AWS_DEFAULT_REGION', 'value': 'us-east-1'},
                {'name': 'RESTIC_CACHE_DIR', 'value': '/tmp/restic-cache'},
            ], [{'name': 'restore', 'mountPath': '/restore'}, {'name': 'credentials', 'mountPath': '/etc/labweaver', 'readOnly': True}, {'name': 'tmp', 'mountPath': '/tmp'}])],
        )
        # The init restic container needs the S3 credentials Secret in lw-test.
        job['spec']['template']['spec']['volumes'].append(
            {'name': 'credentials', 'secret': {'secretName': self.temp_secret, 'defaultMode': 0o400}}
        )
        self.prepare_s3_secret()
        self.run_job(job, NAMESPACE, name, allow_failure=True)
        result = self.result_line(self.job_logs(name, NAMESPACE, check=False))
        if not result:
            # A missing snapshot makes the init container exit before the
            # Python container starts, so its message is the init log.
            result = self.result_line(self.job_logs(name, NAMESPACE, container='restic', check=False))
        return result

    def check_headscale(self, result):
        if not result:
            raise RuntimeError('the Headscale restore Job failed without a result; inspect its logs')
        if result.get('snapshots', 1) < 1:
            self.manual_check('Headscale backup repository has no snapshot yet: run the lw-test vpn headscale-backup CronJob, then re-run the drill')
            return
        if result.get('integrity') != 'ok':
            raise RuntimeError('restored Headscale SQLite failed PRAGMA integrity_check: ' + str(result.get('integrity')))
        print('headscale sqlite: integrity ok, {tables} tables'.format(**result))
        self.manual_check(
            'Headscale device connectivity after restore: register a test device against https://vpn.labweaver.2018wzh.top '
            '(tailscale up --login-server ...) and confirm `headscale nodes list` shows it; this drill cannot fabricate a device.'
        )

    # ---- project Volume comparison ---------------------------------------
    def compare_project_volume(self, project, resource):
        location = self.kubectl(
            'exec', '-n', NAMESPACE, self.primary, '--', 'psql', '--no-psqlrc', '--set=ON_ERROR_STOP=1',
            '--tuples-only', '--no-align', '-d', 'labweaver', '-c',
            "SELECT json_build_object('namespace', namespace, 'refs', refs) FROM resource.resource_locations "
            "WHERE resource_id='" + str(resource) + "' AND project_id='" + str(project) + "' AND kind='volume'",
        ).stdout.decode().strip()
        if not location:
            raise RuntimeError('resource ' + resource + ' is not a Volume of project ' + project)
        record = json.loads(location)
        claim = next((ref for ref in record.get('refs') or [] if ref.get('kind') == 'PersistentVolumeClaim'), None)
        if not claim:
            raise RuntimeError('resource ' + resource + ' has no observed PVC reference')
        namespace = claim['namespace']
        manifest = '\n'.join((
            'set -eu',
            'cd /data',
            "files=$(find . -type f | wc -l)",
            "manifest=$(find . -type f -exec sha256sum {} \\; | sort | sha256sum | awk '{print $1}')",
            "printf 'LW_RESULT {\"files\": %s, \"manifest\": \"%s\"}\\n' \"$files\" \"$manifest\"",
        ))
        source_name = 'lw-restore-source-' + self.suffix
        source = self.job(
            source_name,
            namespace,
            [self.container('hash', self.images()['restic'], manifest, [], [{'name': 'data', 'mountPath': '/data', 'readOnly': True}])],
            [{'name': 'data', 'persistentVolumeClaim': {'claimName': claim['name'], 'readOnly': True}}],
            project_pod=True,
        )
        self.run_job(source, namespace, source_name)
        source_result = self.result_line(self.job_logs(source_name, namespace))
        project = uuid.UUID(project)
        resource = uuid.UUID(resource)
        repository = 's3:https://minio.' + NAMESPACE + '.svc:9000/' + BACKUP_STORE['bucket'] + '/projects/' + project.hex + '/' + resource.hex
        restore_name = 'lw-restore-project-' + self.suffix
        restore_script = '\n'.join((
            'set -eu',
            "count=$(restic snapshots --no-lock --json | grep -o '\"id\"' | wc -l)",
            '[ "$count" -gt 0 ] || { echo "LW_RESULT {\\"snapshots\\": 0}"; exit 3; }',
            'mkdir -p /restore',
            'restic restore latest --no-lock --target /restore',
            'cd /restore/data',
            "files=$(find . -type f | wc -l)",
            "manifest=$(find . -type f -exec sha256sum {} \\; | sort | sha256sum | awk '{print $1}')",
            "printf 'LW_RESULT {\"snapshots\": %s, \"files\": %s, \"manifest\": \"%s\"}\\n' \"$count\" \"$files\" \"$manifest\"",
        ))
        restore = self.job(
            restore_name,
            NAMESPACE,
            [self.container('restic', self.images()['restic'], restore_script, [
                {'name': 'RESTIC_REPOSITORY', 'value': repository},
                {'name': 'RESTIC_PASSWORD', 'valueFrom': {'secretKeyRef': {'name': self.volume_secret, 'key': 'password'}}},
                {'name': 'AWS_ACCESS_KEY_ID', 'valueFrom': {'secretKeyRef': {'name': self.volume_secret, 'key': 'access-key'}}},
                {'name': 'AWS_SECRET_ACCESS_KEY', 'valueFrom': {'secretKeyRef': {'name': self.volume_secret, 'key': 'secret-key'}}},
                {'name': 'SSL_CERT_FILE', 'value': '/etc/labweaver/ca.crt'},
                {'name': 'AWS_DEFAULT_REGION', 'value': 'us-east-1'},
                {'name': 'RESTIC_CACHE_DIR', 'value': '/tmp/restic-cache'},
            ], [{'name': 'restore', 'mountPath': '/restore'}, {'name': 'credentials', 'mountPath': '/etc/labweaver', 'readOnly': True}, {'name': 'tmp', 'mountPath': '/tmp'}])],
            [{'name': 'restore', 'emptyDir': {}}, {'name': 'credentials', 'secret': {'secretName': self.volume_secret, 'defaultMode': 0o400}}, {'name': 'tmp', 'emptyDir': {}}],
        )
        self.prepare_s3_secret()
        self.run_job(restore, NAMESPACE, restore_name, allow_failure=True)
        return {'source': source_result, 'restored': self.result_line(self.job_logs(restore_name, NAMESPACE, check=False))}

    def check_project(self, result):
        if not result['restored']:
            raise RuntimeError('the project Volume restore Job failed without a result; inspect its logs')
        if result['restored'].get('snapshots', 0) < 1:
            self.manual_check('the project Volume repository has no snapshot yet; run its backup-<id> CronJob, then repeat the drill')
            return
        if result['source'].get('manifest') != result['restored'].get('manifest'):
            raise RuntimeError(
                'project Volume manifest differs after restore (source files=' + str(result['source'].get('files'))
                + ', restored files=' + str(result['restored'].get('files'))
                + '); quiesce the volume before drilling to exclude live writes'
            )
        print('project Volume restore matches: {files} files, manifest {manifest}'.format(**result['restored']))

    # ---- CNPG/Barman inventory -------------------------------------------
    def check_barman_inventory(self):
        stores = self.kubectl('get', 'objectstores.barman.cloudnative-pg.io', '-n', NAMESPACE, '-o', 'json', check=False)
        backups = self.kubectl('get', 'backups.postgresql.cnpg.io', '-n', NAMESPACE, '-o', 'json', check=False)
        has_store = stores.returncode == 0 and json.loads(stores.stdout or b'{}').get('items')
        has_backup = backups.returncode == 0 and json.loads(backups.stdout or b'{}').get('items')
        if not has_store or not has_backup:
            self.manual_check(
                'CNPG/Barman point-in-time restore: no ObjectStore/Backup resource is configured in lw-test. '
                'The drill restored a logical pg_dump copy; configure the locked Barman plugin store and a scheduled '
                'backup, then repeat this drill to prove continuous archiving.'
            )

    # ---- Kubernetes plumbing ---------------------------------------------
    def images(self):
        lock = self.lock()
        return {
            'restic': lock['platform_container_images']['restic'],
            'pi_base': lock['platform_container_images']['pi_base'],
        }

    @staticmethod
    def lock():
        import yaml

        return yaml.safe_load((Path(__file__).resolve().parent / 'versions.lock.yml').read_text())

    def container(self, name, image, script, env, mounts, command=None):
        spec = {
            'name': name,
            'image': image,
            'env': env,
            'resources': {'requests': {'cpu': '100m', 'memory': '256Mi'}, 'limits': {'cpu': '2', 'memory': '2Gi'}},
            # Reading another pod's user-namespace files (uid 1000 on the same
            # node) needs DAC_OVERRIDE; it is in the baseline PSA allowlist.
            'securityContext': {'allowPrivilegeEscalation': False, 'readOnlyRootFilesystem': True, 'capabilities': {'drop': ['ALL'], 'add': ['DAC_OVERRIDE', 'CHOWN', 'FOWNER']}},
            'volumeMounts': mounts,
        }
        if command is not None:
            spec['command'] = command
        elif script is not None:
            spec['command'] = ['sh', '-c', script]
        return spec

    def job(self, name, namespace, containers, volumes, init=None, project_pod=False, node_selector=None):
        pod = {
            'restartPolicy': 'Never',
            'automountServiceAccountToken': False,
            'securityContext': {'runAsUser': 0, 'runAsGroup': 0, 'seccompProfile': {'type': 'RuntimeDefault'}},
            'containers': containers,
            'volumes': volumes,
        }
        if node_selector:
            pod['nodeSelector'] = node_selector
        if project_pod:
            # The project-pods VAP requires the LabWeaver runtime class and a
            # user namespace; the volume's PV affinity keeps it on its node.
            pod.update({'runtimeClassName': 'labweaver-user', 'hostUsers': False, 'priorityClassName': 'lw-user'})
        if init:
            pod['initContainers'] = init
        return {
            'apiVersion': 'batch/v1',
            'kind': 'Job',
            'metadata': {
                'name': name,
                'namespace': namespace,
                'labels': {'labweaver.io/restore-drill': 'true', 'labweaver.io/stage': 'test'},
            },
            'spec': {
                'backoffLimit': 0,
                'activeDeadlineSeconds': self.args.timeout,
                'ttlSecondsAfterFinished': 86400,
                'template': {'metadata': {'labels': {'labweaver.io/restore-drill': 'true'}}, 'spec': pod},
            },
        }

    def run_job(self, definition, namespace, name, allow_failure=False):
        self.apply(definition)
        self.created_jobs.append((namespace, name))
        deadline = time.monotonic() + self.args.timeout + 120
        while time.monotonic() < deadline:
            job = self.get_json('get', 'job', name, '-n', namespace)
            status = job.get('status', {})
            if status.get('succeeded'):
                return
            if status.get('failed'):
                break
            time.sleep(3)
        logs = self.job_logs(name, namespace, check=False)
        if allow_failure:
            return
        raise RuntimeError('restore Job ' + namespace + '/' + name + ' did not succeed; logs:\n' + logs[-4000:])

    def job_logs(self, name, namespace, check=True, container=None):
        argv = ['logs', 'job/' + name, '-n', namespace]
        if container:
            argv += ['-c', container]
        return self.kubectl(*argv, check=check).stdout.decode(errors='replace')

    @staticmethod
    def result_line(logs):
        for line in reversed(logs.splitlines()):
            if line.startswith('LW_RESULT '):
                return json.loads(line[len('LW_RESULT '):])
        return {}

    def prepare_s3_secret(self):
        if all(
            self.kubectl('get', 'secret', name, '-n', NAMESPACE, check=False).returncode == 0
            for name in (self.temp_secret, self.volume_secret)
        ):
            return
        # The Headscale backup owns its own restic repository and key material
        # (`lw-<stage>-vpn/lw-headscale-backup`); the platform artifacts use the
        # nightly restic password plus the artifact-store S3 keys. Mixing them
        # makes restic reject the repository as the wrong password.
        headscale = self.secret_data('lw-headscale-backup', NAMESPACE + '-vpn')
        data = {
            'password': headscale.get('password'),
            'access-key': headscale.get('access-key'),
            'secret-key': headscale.get('secret-key'),
            'ca.crt': headscale.get('ca.crt'),
        }
        if any(value is None for value in data.values()):
            raise RuntimeError('Headscale backup credentials are incomplete in the cluster')
        self.apply({
            'apiVersion': 'v1',
            'kind': 'Secret',
            'metadata': {'name': self.temp_secret, 'namespace': NAMESPACE, 'labels': {'labweaver.io/restore-drill': 'true'}},
            'type': 'Opaque',
            'data': data,
        })
        restic = self.secret_data(RESTIC_SECRET, BACKUP_NAMESPACE)
        artifact = self.secret_data('lw-artifact-store', NAMESPACE)
        stage_ca = self.secret_data('stage-ca', NAMESPACE)
        volume = {
            'password': restic.get('password'),
            'access-key': artifact.get('access-key'),
            'secret-key': artifact.get('secret-key'),
            'ca.crt': stage_ca.get('tls.crt'),
        }
        if any(value is None for value in volume.values()):
            raise RuntimeError('restore drill credentials are incomplete in the cluster')
        self.apply({
            'apiVersion': 'v1',
            'kind': 'Secret',
            'metadata': {'name': self.volume_secret, 'namespace': NAMESPACE, 'labels': {'labweaver.io/restore-drill': 'true'}},
            'type': 'Opaque',
            'data': volume,
        })

    # ---- cleanup ---------------------------------------------------------
    def drop_scratch(self):
        self.kubectl(
            'exec', '-n', NAMESPACE, self.primary, '--', 'psql', '--no-psqlrc', '-d', 'postgres', '-c',
            'DROP DATABASE IF EXISTS "' + self.scratch_database + '"', check=False,
        )

    def cleanup(self):
        if self.keep:
            print('keeping restore Jobs and the scratch database (' + self.scratch_database + ')')
            return
        for namespace, name in getattr(self, 'created_jobs', []):
            self.kubectl('delete', 'job', name, '-n', namespace, '--ignore-not-found', '--wait=false', check=False)
        if getattr(self, 'primary', None):
            self.drop_scratch()
        self.kubectl('delete', 'secret', self.temp_secret, '-n', NAMESPACE, '--ignore-not-found', check=False)
        self.kubectl('delete', 'secret', self.volume_secret, '-n', NAMESPACE, '--ignore-not-found', check=False)


if __name__ == '__main__':
    sys.exit(main())
