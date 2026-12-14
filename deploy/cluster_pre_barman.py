#!/usr/bin/env python3
"""One production logical recovery point before the first Barman rollout.

capture needs separate read/exec approval for the named CNPG revision. verify
has no Kubernetes client or target option: restore always creates and destroys
an offline, memory-only local PG17. Retain the encrypted repository, snapshot
ID, site/version lock and independently escrowed random password together with
the approval record. This is neither continuous WAL nor a production restore.
"""
import argparse
from contextlib import contextmanager
from dataclasses import dataclass
from datetime import datetime, timezone
import hashlib
import json
import os
from pathlib import Path
import re
import resource
import shutil
import signal
import stat
import subprocess
import sys
from uuid import UUID

import yaml

ROOT = Path(__file__).resolve().parents[1]
LOCK = yaml.safe_load((ROOT / 'deploy/versions.lock.yml').read_text())
PG = LOCK['high_availability']['cnpg']['postgres_image']
DB = 'labweaver'
DOMAINS = ('platform', 'resource', 'sandbox', 'workspace', 'experiment', 'access')
SCHEMAS = set(DOMAINS) | {'platform_meta', 'public'}
ROLES = {f'lw_{d}_{r}' for d in DOMAINS for r in ('owner', 'migration', 'runtime')} | {
    'lw_release_coordinator', 'lw_provisioner'}
GIB = 1 << 30
DOCKER = ['docker', '--host=unix:///var/run/docker.sock']
ENV = {'PATH': '/usr/local/bin:/usr/bin:/bin', 'LANG': 'C', 'HOME': '/nonexistent'}
PIPE = subprocess.PIPE
NULL = subprocess.DEVNULL


class Stop(Exception):
    """Only fixed, non-sensitive diagnostics may reach the console."""


def require(condition, message):
    if not condition:
        raise Stop(message)


def run(cmd, data=None, *, env=ENV, timeout=120):
    result = subprocess.run(cmd, input=data, stdin=NULL if data is None else None,
                            stdout=PIPE, stderr=NULL, timeout=timeout, env=env)
    require(result.returncode == 0, 'command failed: ' + Path(cmd[0]).name)
    return result.stdout


@dataclass(frozen=True)
class Approval:
    cluster: str
    uid: str
    revision: str

    def validate(self, cluster_uid, source):
        meta = source['metadata']
        require(cluster_uid == self.cluster and meta['uid'] == self.uid and meta['resourceVersion'] == self.revision,
                'cluster UID, database UID or approved revision mismatch')
        require(meta['name'] == 'business-db' and meta['namespace'] == 'lw-prod' and not meta.get('deletionTimestamp')
                and meta['labels']['labweaver.io/stage'] == 'prod'
                and meta['annotations']['labweaver.io/managed-by'] == 'v3-bootstrap', 'unmanaged database')
        spec, status = source['spec'], source['status']
        primary = status['currentPrimary']
        require(spec['instances'] == status['readyInstances'] == len(set(status['instanceNames'])) >= 2
                and primary in status['instanceNames'] and re.fullmatch(r'business-db-[1-9][0-9]*', primary)
                and status['targetPrimary'] == primary and spec.get('imageName') == PG
                and not spec.get('plugins') and not spec.get('backup', {}).get('barmanObjectStore')
                and spec['primaryUpdateStrategy'] == 'unsupervised'
                and any(c['type'] == 'Ready' and c['status'] == 'True' for c in status['conditions']),
                'requires a stable pre-Barman production primary and ready standby')
        return primary


class Production:
    def __init__(self, approval):
        self.approval = approval
        self.kube = ['kubectl', '--kubeconfig', os.environ['KUBECONFIG']]
        uid = run([*self.kube, 'get', 'namespace', 'kube-system', '-o', 'jsonpath={.metadata.uid}']).decode()
        source = self.database()
        self.primary = approval.validate(uid, source)
        pod = self.pod(self.primary, 'primary')
        self.pod_uid = pod['metadata']['uid']
        self.standby = set()
        nodes = {pod['spec']['nodeName']}
        for name in source['status']['instanceNames']:
            if name == self.primary:
                continue
            replica = self.pod(name, 'replica')
            require(replica['spec']['nodeName'] not in nodes, 'standby shares a failure domain')
            nodes.add(replica['spec']['nodeName'])
            self.standby.add((name, replica['status']['podIP']))
        self.command = self.kube + ['-n', 'lw-prod', 'exec', '-i', self.primary, '-c', 'postgres', '--']
        self.socket = '/controller/run'

    def database(self):
        return json.loads(run([*self.kube, '-n', 'lw-prod', 'get', 'clusters.postgresql.cnpg.io', 'business-db', '-o', 'json']))

    def pod(self, name, role):
        require(re.fullmatch(r'business-db-[1-9][0-9]*', name), 'unexpected database pod')
        pod = json.loads(run([*self.kube, '-n', 'lw-prod', 'get', 'pod', name, '-o', 'json']))
        meta = pod['metadata']
        require(not meta.get('deletionTimestamp') and meta['labels'].get('cnpg.io/instanceRole') == role
                and any(r.get('controller') and r['uid'] == self.approval.uid for r in meta['ownerReferences'])
                and any(c['type'] == 'Ready' and c['status'] == 'True' for c in pod['status']['conditions']),
                'production primary ownership or readiness changed')
        return pod

    def check(self):
        db = self.database()
        require(db['metadata']['uid'] == self.approval.uid and not db['metadata'].get('deletionTimestamp')
                and db['status']['currentPrimary'] == db['status']['targetPrimary'] == self.primary
                and self.pod(self.primary, 'primary')['metadata']['uid'] == self.pod_uid, 'primary changed during snapshot')

    def replication(self, query):
        active = query("""SELECT coalesce(json_agg(json_build_array(application_name,host(client_addr))),'[]')
            FROM pg_stat_replication WHERE state='streaming' AND replay_lsn IS NOT NULL
            AND reply_time >= now() - interval '30 seconds'
            AND pg_wal_lsn_diff(pg_current_wal_flush_lsn(),replay_lsn) BETWEEN 0 AND 16777216""")
        require(self.standby <= {tuple(item) for item in active}, 'standby streaming or replay health not proven')


def capacity(size, repo=None):
    # Allow for indexes, full-page WAL and restore workspace. Never allow swap
    # or a tmpfs spill to the host filesystem, including on a failed restore.
    require(type(size) is int and size > 0, 'invalid database size')
    scratch = max(GIB, 3 * size + (512 << 20))
    available = int(re.search(r'MemAvailable:\s+(\d+)', Path('/proc/meminfo').read_text())[1]) * 1024
    require(len(Path('/proc/swaps').read_text().splitlines()) == 1 and available >= scratch + 3 * GIB,
            'swap enabled or insufficient independent recovery memory')
    if repo:
        require(shutil.disk_usage(repo).free >= 2 * size + 2 * GIB, 'insufficient encrypted repository space')
    return scratch


class Isolated:
    socket = '/pg'

    def __init__(self, container):
        self.container = container
        self.command = [*DOCKER, 'exec', '-i', container]

    def check(self):
        obj = json.loads(run([*DOCKER, 'inspect', self.container]))[0]
        cfg = obj['HostConfig']
        require(obj['Id'] == self.container and cfg['NetworkMode'] == 'none' and cfg['ReadonlyRootfs']
                and not cfg['Privileged'] and not cfg.get('Binds') and not cfg.get('PortBindings')
                and all(m['Type'] == 'tmpfs' for m in obj['Mounts']) and '/pg' in cfg['Tmpfs']
                and cfg['Memory'] == cfg['MemorySwap'] > 0 and cfg['LogConfig']['Type'] == 'none',
                'unsafe restore target')


@contextmanager
def isolated(size, image=PG):
    scratch = capacity(size)
    limit = str(scratch + GIB)
    require(image in (PG, LOCK['postgresql']['image']), 'unapproved PostgreSQL image')
    cmd = [*DOCKER, 'run', '--rm', '-d', '--pull=never', '--network=none', '--read-only', '--log-driver=none',
           '--cap-drop=ALL', '--security-opt=no-new-privileges', '--ulimit=core=0', '--user=postgres',
           '--memory', limit, '--memory-swap', limit, '--tmpfs', f'/pg:mode=1777,size={scratch}',
           '--tmpfs', '/tmp:mode=1777,size=32m', '--tmpfs', '/var/lib/postgresql/data:mode=0700,size=1m',
           '--entrypoint=tail', image, '-f', '/dev/null']
    cid = run(cmd).decode().strip()
    require(re.fullmatch('[a-f0-9]{64}', cid), 'invalid local container ID')
    try:
        target = Isolated(cid)
        target.check()
        run([*target.command, 'initdb', '--locale=C', '-E', 'UTF8', '--auth-host=reject', '--auth-local=trust', '-D', '/pg/data'])
        run([*target.command, 'pg_ctl', '-D', '/pg/data', '-o', "-h '' -k /pg -c logging_collector=off", '-l', '/dev/null', '-w', 'start'])
        require(run(psql(target, 'postgres'), b"SELECT current_setting('listen_addresses')='',current_setting('server_version_num')::int/10000=17,NOT EXISTS (SELECT FROM pg_database WHERE datname='labweaver');").strip() == b't|t|t',
                'restore requires a fresh socket-only PG17')
        yield target
    finally:
        run([*DOCKER, 'rm', '-f', cid])


def psql(server, database):
    return [*server.command, 'psql', '-XqAtw', '-v', 'ON_ERROR_STOP=1', '-h', server.socket, '-U', 'postgres', '-d', database]


@contextmanager
def process(command, *, env=ENV, stdin=PIPE, stdout=PIPE):
    child = subprocess.Popen(command, stdin=stdin, stdout=stdout, stderr=NULL, env=env)
    try:
        yield child
    finally:
        if child.poll() is None:
            child.kill()
        child.wait()
        for pipe in (child.stdin, child.stdout):
            if pipe:
                pipe.close()


@contextmanager
def snapshot(server):
    with process(psql(server, DB)) as session:
        def query(sql):
            session.stdin.write((sql + ';\n').encode())
            session.stdin.flush()
            line = session.stdout.readline(8 << 20)
            require(line.endswith(b'\n'), 'metadata query failed or exceeded bound')
            if line in (b't\n', b'f\n'):
                return line == b't\n'
            return json.loads(line)

        info = query("""BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY;
SET LOCAL search_path=pg_catalog; SET LOCAL TIME ZONE 'UTC';
SET LOCAL lock_timeout='5s'; SET LOCAL statement_timeout='5min';
SELECT json_build_array(current_database(),current_user,pg_is_in_recovery(),
 current_setting('server_version_num')::int,pg_database_size(current_database()),pg_export_snapshot(),
 pg_get_userbyid(datdba)) FROM pg_database WHERE datname=current_database()""")
        require(info[:3] == [DB, 'postgres', False] and 170000 <= info[3] < 180000
                and re.fullmatch('[A-F0-9-]+', info[5]) and info[6] == 'lw_provisioner', 'wrong PG17 source or database owner')
        yield query, info
        require(query('SELECT true'), 'snapshot ended prematurely')
        session.stdin.write(b'ROLLBACK;\n')
        session.stdin.close()
        require(session.wait(timeout=15) == 0, 'snapshot close failed')


ROLE_LIST = ','.join("'" + name + "'" for name in sorted(ROLES))
ROLE_QUERY = f"""
SELECT json_build_array(
 (SELECT json_agg(json_build_array(rolname,rolcanlogin,rolinherit,rolsuper,rolcreaterole,rolcreatedb,
    rolreplication,rolbypassrls,rolconnlimit,rolvaliduntil,rolconfig) ORDER BY rolname)
    FROM pg_roles WHERE rolname IN ({ROLE_LIST})),
 (SELECT json_agg(json_build_array(p.rolname,c.rolname,m.admin_option,m.inherit_option,m.set_option)
    ORDER BY p.rolname,c.rolname)
    FROM pg_auth_members m JOIN pg_roles p ON m.roleid=p.oid JOIN pg_roles c ON m.member=c.oid
    WHERE p.rolname IN ({ROLE_LIST}) OR c.rolname IN ({ROLE_LIST})))"""


def role_sql(roles):
    # Never use pg_dumpall: neither role hashes nor other tenants' roles belong
    # here. Reconstruct only the known grants and schema search paths.
    rows, memberships = roles
    require(len(rows) == len(ROLES) and {r[0] for r in rows} == ROLES, 'unexpected application role set')
    sql = []
    for name, login, inherit, su, createrole, createdb, replication, bypass, limit, expires, settings in rows:
        require(not any((su, createrole, createdb, replication, bypass)) and limit == -1 and expires is None
                and login == (not name.endswith('_owner')) and (not inherit or name == 'lw_provisioner'),
                'unsafe or unsupported application role')
        sql.append(f"CREATE ROLE {name} {'LOGIN' if login else 'NOLOGIN'} {'INHERIT' if inherit else 'NOINHERIT'};")
        if name.endswith(('_migration', '_runtime')) or name == 'lw_release_coordinator':
            schema = 'platform_meta' if name == 'lw_release_coordinator' else name.split('_')[1]
            require(settings == [f'search_path={schema}, pg_catalog'], 'unexpected role search path')
            sql.append(f'ALTER ROLE {name} SET search_path={schema},pg_catalog;')
        else:
            require(not settings, 'unexpected role settings')
    expected = [[f'lw_{d}_owner', f'lw_{d}_migration', False, False, True] for d in sorted(DOMAINS)]
    require(memberships == expected, 'unexpected application role membership')
    for parent, child, *_ in expected:
        sql.append(f'GRANT {parent} TO {child} WITH INHERIT FALSE, SET TRUE;')
    return '\n'.join(sql).encode()


CATALOG = """
WITH ns AS (SELECT * FROM pg_namespace WHERE nspname !~ '^pg_' AND nspname <> 'information_schema'),
objects(kind,name,owner,acl) AS (
 SELECT 'schema',nspname::text,nspowner,coalesce(nspacl,acldefault('n',nspowner)) FROM ns
 UNION ALL SELECT 'database',datname,datdba,coalesce(datacl,acldefault('d',datdba)) FROM pg_database WHERE datname=current_database()
 UNION ALL SELECT c.relkind::text,n.nspname||'.'||c.relname,c.relowner,
 coalesce(c.relacl,acldefault((CASE WHEN c.relkind='S' THEN 's' ELSE 'r' END)::"char", c.relowner)) FROM pg_class c
 JOIN ns n ON c.relnamespace=n.oid WHERE c.relkind IN ('r','p','v','m','S')
 UNION ALL SELECT 'column',n.nspname||'.'||c.relname||'.'||a.attname,c.relowner,a.attacl
 FROM pg_attribute a JOIN pg_class c ON a.attrelid=c.oid JOIN ns n ON c.relnamespace=n.oid WHERE a.attacl IS NOT NULL
 UNION ALL SELECT 'function',p.oid::regprocedure::text,p.proowner,coalesce(p.proacl,acldefault('f',p.proowner)) FROM pg_proc p JOIN ns n ON p.pronamespace=n.oid
 UNION ALL SELECT 'default',coalesce(n.nspname,'')||'.'||d.defaclobjtype::text,d.defaclrole,d.defaclacl
 FROM pg_default_acl d LEFT JOIN ns n ON d.defaclnamespace=n.oid)
SELECT json_agg(json_build_array(kind,name,pg_get_userbyid(owner),
 ARRAY(SELECT a::text FROM unnest(acl) a ORDER BY a::text COLLATE "C"))
 ORDER BY kind COLLATE "C",name COLLATE "C",owner::regrole::text COLLATE "C") FROM objects"""


def proof(query):
    require(query("""SELECT NOT EXISTS(SELECT FROM pg_foreign_server)
        AND NOT EXISTS(SELECT FROM pg_publication) AND NOT EXISTS(SELECT FROM pg_subscription
          WHERE subdbid=(SELECT oid FROM pg_database WHERE datname=current_database()))
        AND NOT EXISTS(SELECT FROM pg_largeobject_metadata) AND NOT EXISTS(SELECT FROM pg_user_mapping)
        AND NOT EXISTS(SELECT FROM pg_event_trigger) AND NOT EXISTS(SELECT FROM pg_db_role_setting
          WHERE setdatabase=(SELECT oid FROM pg_database WHERE datname=current_database()))
        AND NOT EXISTS(SELECT FROM pg_class WHERE relpersistence='u')"""), 'unexpected external, unlogged or cluster-local dependencies')
    roles = query(ROLE_QUERY)
    role_sql(roles)
    catalog = query(CATALOG)
    require({name for kind, name, *_ in catalog if kind == 'schema'} == SCHEMAS, 'unexpected database schemas')
    require(all(r[2] in ROLES | {'postgres', 'pg_database_owner'} for r in catalog), 'unexpected object owner')
    tables = [name for kind, name, *_ in catalog if kind == 'r']
    require(all(d + '.schema_migrations' in tables for d in DOMAINS), 'missing domain migrations')
    # Stable across physical tuple reordering; no business values leave SQL.
    sums = ','.join(f"sum(('x'||substr(h,{i},16))::bit(64)::bigint)" for i in (1, 17, 33, 49))
    data = hashlib.sha256(json.dumps(catalog, separators=(',', ':')).encode())
    for table in tables:
        require(re.fullmatch(r'[a-z_][a-z0-9_]*\.[a-z_][a-z0-9_]*', table), 'unsupported relation identifier')
        schema, name = table.split('.')
        summary = query(f"""SELECT json_build_array(count(*),{sums}) FROM
            (SELECT encode(sha256(convert_to(to_jsonb(t)::text,'UTF8')),'hex') AS h
             FROM ONLY "{schema}"."{name}" t OFFSET 0) rows""")
        data.update(json.dumps([table, summary]).encode())
    return {'roles': roles, 'catalogAndRows': data.hexdigest(), 'tables': len(tables)}


# linux/amd64 /usr/bin/restic in the upstream 0.19.1 OCI digest recorded in
# versions.lock.yml. Do not send database bytes to an arbitrary PATH binary.
RESTIC_SHA = '20d4142678d0d95ec11a4759def1b73fd9190abc9ca19e4b62d067c0b387e639'


def safe_path(path, directory=False):
    info = path.lstat()
    require(path.is_absolute() and path == path.resolve() and not path.is_relative_to(ROOT)
            and info.st_uid == os.getuid() and stat.S_IMODE(info.st_mode) == (0o700 if directory else 0o600)
            and (stat.S_ISDIR(info.st_mode) if directory else stat.S_ISREG(info.st_mode) and info.st_nlink == 1),
            'require private external directory (0700) or regular password file (0600)')


def digest_id(value):
    require(isinstance(value, str) and re.fullmatch('[0-9a-f]{64}', value), 'invalid digest or snapshot ID')
    return value


def transfer(stream, destination, maximum):
    digest = hashlib.sha256()
    size = 0
    while chunk := stream.read(1 << 20):
        size += len(chunk)
        require(size <= maximum, 'archive exceeds approved capacity')
        digest.update(chunk)
        destination.write(chunk)
    require(size > 0, 'empty archive')
    return {'bytes': size, 'sha256': digest.hexdigest()}


class Repository:
    def __init__(self, path, password, binary):
        safe_path(path, True)
        safe_path(password.parent, True)
        safe_path(password)
        require(not password.is_relative_to(path) and not path.is_relative_to(password.parent),
                'escrow and repository must be separate')
        require(password.stat().st_size in (64, 65) and re.fullmatch(rb'[0-9a-f]{64}\n?', password.read_bytes()),
                'require an independently escrowed 256-bit random hex key')
        require(binary.is_absolute() and binary.resolve() == binary and binary.is_file()
                and not binary.stat().st_mode & 0o022 and hashlib.sha256(binary.read_bytes()).hexdigest() == RESTIC_SHA,
                'expected pinned restic 0.19.1 linux/amd64')
        self.path = path
        self.cmd = [str(binary), '--no-cache', '--quiet', '--json', '--repo', str(path), '--password-file', str(password)]
        self.env = {**ENV, 'TMPDIR': '/dev/shm', 'GOMAXPROCS': '2'}

    def restic(self, *args, data=None):
        return run([*self.cmd, *args], data, env=self.env, timeout=3600)

    def backup(self, filename):
        return [*self.cmd, 'backup', '--host', 'lw-prod-business-db', '--stdin', '--stdin-filename', filename]

    @staticmethod
    def snapshot_id(output):
        result = json.loads(output.splitlines()[-1])
        require(result['message_type'] == 'summary', 'missing restic commit')
        return digest_id(result['snapshot_id'])

    def archive(self, producer, max_size):
        # Hold the receiving stdin open until the producer exits successfully.
        # A failed pg_dump kills restic, rather than committing EOF on a prefix.
        with process(self.backup('database.dump'), env=self.env) as receiver:
            with process(producer, stdin=NULL) as source:
                summary = transfer(source.stdout, receiver.stdin, max_size)
                require(source.wait(timeout=30) == 0, 'pg_dump interrupted')
            receiver.stdin.close()
            output = receiver.stdout.read()
            require(receiver.wait(timeout=60) == 0, 'archive encryption failed')
        return self.snapshot_id(output), summary


def capture(server, approval, repo):
    require(not any(repo.path.iterdir()), 'require a new empty repository; never overwrite a recovery point')
    server.check()
    with snapshot(server) as (query, info):
        size = info[4]
        capacity(size, repo.path)
        if isinstance(server, Production):
            server.replication(query)
        manifest = {'version': 1, 'database': DB, 'approval': vars(approval), 'pgVersion': info[3],
                    'databaseBytes': size, 'at': datetime.now(timezone.utc).isoformat(), 'proof': proof(query)}
        repo.restic('init')
        dump = [*server.command, 'pg_dump', '--no-password', '-h', server.socket, '-U', 'postgres',
                '--format=custom', '--create', '--lock-wait-timeout=5s', '--snapshot', info[5], '--dbname', DB]
        manifest['archive'], manifest['content'] = repo.archive(dump, size * 2 + GIB)
    server.check()
    encoded = json.dumps(manifest, sort_keys=True).encode()
    return repo.snapshot_id(run(repo.backup('manifest.json'), encoded, env=repo.env))


def verify(repo, approval, manifest_id, image=PG):
    # Authenticate every pack before decrypting any SQL into an isolated server.
    repo.restic('check', '--read-data')
    manifest = json.loads(repo.restic('dump', digest_id(manifest_id), '/manifest.json'))
    require(manifest['version'] == 1 and manifest['database'] == DB and manifest['approval'] == vars(approval)
            and 170000 <= manifest['pgVersion'] < 180000, 'manifest does not match approval')
    roles = role_sql(manifest['proof']['roles'])
    with isolated(manifest['databaseBytes'], image) as target:
        target.check()
        run(psql(target, 'postgres'), roles)
        command = [*target.command, 'pg_restore', '--no-password', '-h', target.socket, '-U', 'postgres',
                   '--exit-on-error', '--create', '-d', 'postgres']
        with process(command, stdout=NULL) as restore:
            with process([*repo.cmd, 'dump', digest_id(manifest['archive']), '/database.dump'],
                         env=repo.env, stdin=NULL) as source:
                actual = transfer(source.stdout, restore.stdin, manifest['content']['bytes'])
                require(source.wait(timeout=60) == 0 and manifest['content'] == actual, 'archive digest mismatch')
            restore.stdin.close()
            require(restore.wait(timeout=3600) == 0, 'isolated pg_restore failed')
        with snapshot(target) as (query, _):
            require(proof(query) == manifest['proof'], 'restored catalog, privileges or application data mismatch')
    return {'manifest': manifest_id, 'archive': manifest['archive'], 'snapshotUTC': manifest['at'],
            'tables': manifest['proof']['tables'], **actual}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('operation', choices=('capture', 'verify'))
    parser.add_argument('--cluster-uid', type=UUID, required=True)
    parser.add_argument('--source-uid', type=UUID, required=True)
    parser.add_argument('--source-resource-version', required=True)
    parser.add_argument('--repository', type=Path, required=True)
    parser.add_argument('--password-file', type=Path, required=True)
    parser.add_argument('--restic', type=Path, required=True)
    parser.add_argument('--manifest')
    parser.add_argument('--approve-prod-read', action='store_true')
    args = parser.parse_args()
    require(re.fullmatch('[1-9][0-9]*', args.source_resource_version), 'invalid revision')
    approval = Approval(str(args.cluster_uid), str(args.source_uid), args.source_resource_version)
    capacity(1)
    repo = Repository(args.repository, args.password_file, args.restic)
    if args.operation == 'capture':
        require(args.approve_prod_read and args.manifest is None, 'explicit production read approval required')
        device = repo.path.stat().st_dev
        require(Path(f'/sys/dev/block/{os.major(device)}:{os.minor(device)}').exists(),
                'capture requires a persistent local block device on the independent backup host')
        run([*DOCKER, 'image', 'inspect', PG, '--format', '{{.Id}}'])
        manifest = capture(Production(approval), approval, repo)
        print('Encrypted snapshot pending verification:', manifest, flush=True)
    else:
        require(not args.approve_prod_read, 'verify never uses production access')
        manifest = digest_id(args.manifest)
    print('Isolated restore verified:', json.dumps(verify(repo, approval, manifest)))


if __name__ == '__main__':
    os.umask(0o077)
    resource.setrlimit(resource.RLIMIT_CORE, (0, 0))
    signal.signal(signal.SIGTERM, signal.default_int_handler)
    try:
        main()
    except Stop as error:
        sys.exit(str(error))
    except (Exception, KeyboardInterrupt) as error:
        sys.exit('Recovery point not verified: ' + type(error).__name__)
