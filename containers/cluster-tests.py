#!/usr/bin/env python3
"""Cluster-only behavior runner. One CREATEDB database per exact libtest case."""
import json
import os
from pathlib import Path
import subprocess
import sys
import urllib.parse
import shutil
import tempfile
import time
import uuid
sys.path.insert(0, str(Path(__file__).resolve().parent))
from cluster_auth import verification_environment

ROOT = Path('/workspace')
suite = sys.argv[1]
if os.environ.get('LABWEAVER_STAGE') not in ('dev', 'test'):
    raise SystemExit('full suites refuse prod or an unspecified stage')
if Path('/var/run/docker.sock').exists() or os.environ.get('DOCKER_HOST'):
    raise SystemExit('Docker/testcontainers are forbidden in cluster test runners')
if suite == 'web':
    subprocess.run(['pnpm', '--dir', 'web', 'test'], cwd=ROOT, check=True)
    raise SystemExit(0)
packages = {
    'contracts': {'contracts', 'auth', 'persistence', 'supervisor-service', 'access-gateway'},
    'sandbox': {'sandbox-service', 'resource-service'},
    'workspace': {'workspace-service', 'resource-service'},
    'experiment': {'experiment-service', 'resource-service'},
    'credits': {'resource-service'}, 'network': {'resource-service'},
    'vm': {'resource-service'}, 'gpu': {'resource-service'},
    'recovery': {'persistence', 'resource-service', 'sandbox-service', 'supervisor-service'},
}[suite]
url = os.environ['LABWEAVER_TEST_DATABASE_URL']
parsed = urllib.parse.urlsplit(url)
if not parsed.hostname or parsed.hostname not in ('business-db-rw', f'business-db-rw.lw-{os.environ["LABWEAVER_STAGE"]}.svc'):
    raise SystemExit('test database role must point at this stage business-db-rw')
# psql credentials remain in env, never argv/output. No superuser or cross-stage fallback.
# libpq expands a URI only as the dbname argument, not in PGDATABASE; split it into libpq
# variables so the runner's uid 1000 (no passwd entry) never becomes the default user.
query = dict(urllib.parse.parse_qsl(parsed.query))
libpq = {'PGHOST': parsed.hostname, 'PGPORT': str(parsed.port or 5432), 'PGUSER': urllib.parse.unquote(parsed.username or ''),
         'PGPASSWORD': urllib.parse.unquote(parsed.password or ''), 'PGDATABASE': parsed.path.lstrip('/'),
         'PGSSLMODE': query.get('sslmode', 'verify-full'), 'PGSSLROOTCERT': query.get('sslrootcert', '')}
def sql(statement):
    return subprocess.check_output(['psql', '--no-psqlrc', '--set=ON_ERROR_STOP=1', '--tuples-only', '--no-align'], input=statement, text=True, env={**os.environ, **libpq})
def drop_database(database):
    # The owner (lw_test) may refuse new connections; it cannot terminate other roles'
    # sessions (e.g. the CNPG metrics exporter, which scrapes every database briefly).
    # Close the database, then retry the forced drop until those short sessions end.
    sql(f'ALTER DATABASE "{database}" WITH ALLOW_CONNECTIONS false;')
    deadline = time.monotonic() + 120
    while True:
        try:
            sql(f'DROP DATABASE "{database}" WITH (FORCE);')
            return
        except subprocess.CalledProcessError:
            if time.monotonic() >= deadline:
                raise
            time.sleep(2)
identity = sql('SELECT rolcreatedb AND NOT rolsuper AND NOT rolcreaterole AND NOT rolreplication FROM pg_roles WHERE rolname = current_user;').strip()
if identity != 't':
    raise SystemExit('test database login must have CREATEDB, not superuser/CREATEROLE/replication')
inventory = json.loads((ROOT / 'containers/test-inventory.json').read_text())
Path('/tmp/artifact-staging').mkdir(mode=0o700, exist_ok=True)
count = 0
failures = []
exit_code = 0
if suite == 'contracts':
    count += 1
    try:
        from cluster_boundary import verify_stage_boundary
        print(json.dumps(verify_stage_boundary(os.environ['LABWEAVER_STAGE'])), flush=True)
    except Exception as error:
        failures.append({'package': 'cluster-boundary', 'test': 'kubernetes_stage_and_runner_identity_fence', 'detail': str(error), 'exitCode': 1})
        exit_code = 1
GATEWAY_SOURCE = Path('/run/gateway-config-source')
GATEWAY_TLS = Path('/run/gateway-tls')

def gateway_environment(directory, case_url):
    """Real stage access-gateway config, re-pointed at 0600 copies and this case's database."""
    required = ['config.yaml', 'ca.pem', 'browser-client-secret', 'service-client-secret', 'session-keyring']
    missing = [name for name in required if not (GATEWAY_SOURCE / name).is_file()] + [name for name in ('tls.crt', 'tls.key') if not (GATEWAY_TLS / name).is_file()]
    if missing:
        raise SystemExit('access-gateway tests require the mounted stage gateway configuration; missing: ' + ', '.join(missing))
    def copy(source, name):
        fd = os.open(Path(directory) / name, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
        with os.fdopen(fd, 'wb') as output, open(source, 'rb') as stream:
            shutil.copyfileobj(stream, output)
    for name in required[1:]:
        copy(GATEWAY_SOURCE / name, name)
    for name in ('tls.crt', 'tls.key'):
        copy(GATEWAY_TLS / name, name)
    fd = os.open(Path(directory) / 'database-url', os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    with os.fdopen(fd, 'w') as output:
        output.write(case_url)
    text = (GATEWAY_SOURCE / 'config.yaml').read_text()
    if '/etc/labweaver/' not in text or '/run/tls/' not in text:
        raise SystemExit('access-gateway stage configuration no longer uses the reviewed file-reference layout')
    text = text.replace('/etc/labweaver/', directory + '/').replace('/run/tls/', directory + '/')
    fd = os.open(Path(directory) / 'config.yaml', os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    with os.fdopen(fd, 'w') as output:
        output.write(text)
    return {'LABWEAVER_TEST_GATEWAY_CONFIG': str(Path(directory) / 'config.yaml')}
if 'access-gateway' in packages and not any(target['package'] == 'access-gateway' for target in inventory.values()):
    raise SystemExit('access-gateway test binaries are missing from the runner inventory; refusing to skip them')
# vm/gpu/network run only their dedicated integration target; every other suite
# excludes those cluster-only targets so each suite exercises exactly its scope.
dedicated = f'cluster_{suite}' if suite in ('vm', 'gpu', 'network') else None
if dedicated and not any(target['target'] == dedicated for target in inventory.values()):
    raise SystemExit(f'{dedicated} test binary is missing from the runner inventory; refusing to skip it')
for binary, target in inventory.items():
    package = target['package']
    if package not in packages:
        continue
    if (target['target'] != dedicated) if dedicated else target['target'].startswith('cluster_'):
        continue
    for case in target['tests']:
        database = f'lw_{os.environ["LABWEAVER_STAGE"]}_test_{uuid.uuid4().hex}'
        template = os.environ['LABWEAVER_TEST_DATABASE_TEMPLATE']
        if template != 'lw_test_template':
            raise SystemExit('unexpected test database template')
        sql(f'CREATE DATABASE "{database}" TEMPLATE "{template}";')
        case_url = urllib.parse.urlunsplit(parsed._replace(path='/' + database))
        env = {**os.environ, 'LABWEAVER_TEST_DATABASE_URL': case_url, 'DATABASE_URL': case_url, 'DOCKER_HOST': 'unix:///nonexistent/testcontainers-forbidden.sock'}
        try:
            with verification_environment() as identity, tempfile.TemporaryDirectory(prefix='lw-gateway-') as gateway_dir:
                extra = gateway_environment(gateway_dir, case_url) if package == 'access-gateway' else {}
                completed = subprocess.run([binary, '--exact', case, '--test-threads=1', '--include-ignored'], cwd=ROOT, env={**env, **identity, **extra})
            count += 1
            if completed.returncode:
                failures.append({'package': package, 'binary': binary, 'test': case, 'exitCode': completed.returncode})
                if not exit_code:
                    exit_code = completed.returncode
        finally:
            drop_database(database)
if count == 0:
    raise SystemExit(f'no actual tests found for suite {suite}; refusing empty success')
print(json.dumps({'suite': suite, 'cases': count, 'passed': count - len(failures), 'failed': len(failures), 'failures': failures, 'stage': os.environ['LABWEAVER_STAGE']}), flush=True)
raise SystemExit(exit_code)
