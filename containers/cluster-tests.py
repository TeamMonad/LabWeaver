#!/usr/bin/env python3
"""Cluster-only behavior runner. One CREATEDB database per exact libtest case."""
import json
import os
from pathlib import Path
import subprocess
import sys
import urllib.parse
import uuid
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
    'contracts': {'contracts', 'auth', 'persistence', 'supervisor-service'},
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
def sql(statement):
    return subprocess.check_output(['psql', '--no-psqlrc', '--set=ON_ERROR_STOP=1', '--tuples-only', '--no-align'], input=statement, text=True, env={**os.environ, 'PGDATABASE': url}, stderr=subprocess.DEVNULL)
identity = sql('SELECT rolcreatedb AND NOT rolsuper AND NOT rolcreaterole AND NOT rolreplication FROM pg_roles WHERE rolname = current_user;').strip()
if identity != 't':
    raise SystemExit('test database login must have CREATEDB, not superuser/CREATEROLE/replication')
inventory = json.loads((ROOT / 'containers/test-inventory.json').read_text())
Path('/tmp/artifact-staging').mkdir(mode=0o700, exist_ok=True)
count = 0
failures = []
blocked = []
exit_code = 0
for binary, target in inventory.items():
    package = target['package']
    if package not in packages:
        continue
    # Main explicitly blocks the legacy destructive realm-key deletion fixture until rewritten.
    blocked_names = {'configured_keycloak_completes_pkce_exchange_and_provider_logout'}
    for case in target['tests']:
        if case in blocked_names:
            blocked.append({'package': package, 'test': case, 'reason': 'legacy fixture deletes realm key providers; awaiting read-only stage rewrite'})
            continue
        database = f'lw_{os.environ["LABWEAVER_STAGE"]}_test_{uuid.uuid4().hex}'
        template = os.environ['LABWEAVER_TEST_DATABASE_TEMPLATE']
        if template != 'lw_test_template':
            raise SystemExit('unexpected test database template')
        sql(f'CREATE DATABASE "{database}" TEMPLATE "{template}";')
        case_url = urllib.parse.urlunsplit(parsed._replace(path='/' + database))
        env = {**os.environ, 'LABWEAVER_TEST_DATABASE_URL': case_url, 'DATABASE_URL': case_url, 'DOCKER_HOST': 'unix:///nonexistent/testcontainers-forbidden.sock'}
        try:
            with verification_environment() as identity:
                completed = subprocess.run([binary, '--exact', case, '--test-threads=1', '--include-ignored'], cwd=ROOT, env={**env, **identity})
            count += 1
            if completed.returncode:
                failures.append({'package': package, 'binary': binary, 'test': case, 'exitCode': completed.returncode})
                if not exit_code:
                    exit_code = completed.returncode
        finally:
            sql(f'DROP DATABASE "{database}" WITH (FORCE);')
if count == 0:
    raise SystemExit(f'no actual tests found for suite {suite}; refusing empty success')
print(json.dumps({'suite': suite, 'cases': count, 'passed': count - len(failures), 'failed': len(failures), 'blocked': blocked, 'failures': failures, 'stage': os.environ['LABWEAVER_STAGE']}), flush=True)
raise SystemExit(exit_code)
