#!/usr/bin/env -S python3 -I
"""Capacity load test: start one small container sandbox per test account.

The plan this script executes (M12 capacity acceptance):

* create (or reuse) one dedicated load-test project and raise its quota to
  ``--environments`` x (1 CPU, 2 GiB) through the platform admin API; when the
  platform pool cannot supply that much, report the real ceiling and stop --
  the script never widens a pool itself;
* provision one distinct account per environment (the verification secret's
  existing users first, then ``POST /api/v1/admin/accounts`` for the rest),
  give each account editor access to the project, and start one sandbox of the
  builtin 1 CPU / 2 GiB profile concurrently (``--concurrency``);
* sample the project namespace every ``--sample-interval`` seconds: Running /
  Pending pod counts, Pending reasons (insufficient cpu/memory, unbound PVC,
  Kueue not admitted, image pull, other), and the creation-to-Ready latency
  distribution (p50/p95/max);
* release half of the Ready environments and time the remaining Pending pods
  until they reach Running (queue drain after capacity frees);
* compare the project's Credits ledger before and after: every new charge must
  appear exactly once per charge id and the account balance arithmetic must
  hold. Duplicate charges are reported as a failure.

Inputs (never invented, never printed):

* ``LABWEAVER_BOOTSTRAP_VARS`` (or ``--bootstrap-vars``): the protected site
  file, absolute, regular, mode 0600, outside the repository;
* the ``lw-verification-auth`` secret in namespace ``lw-<stage>`` (read with
  kubectl): admin credentials, the two verification users, issuer and CA;
* ``KUBECONFIG`` (or ``--kubeconfig``): absolute path to a cluster admin
  kubeconfig. kubectl must reach the API server directly -- run with NO_PROXY
  covering the cluster addresses when a shell proxy is configured.

prod is refused: this script creates load and is only meaningful on dev/test.

Exit status: 0 on a complete run without failures, 1 on any failed step (the
Markdown summary and ``--json`` detail name the failure point), 2 on usage.
"""
import sys

sys.dont_write_bytecode = True

import argparse
import base64
import json
import math
import os
import re
import ssl
import subprocess
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
import uuid
from collections import Counter
from concurrent.futures import ThreadPoolExecutor, as_completed
from decimal import Decimal
from pathlib import Path

import yaml

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / 'deploy'))
from cluster_site import Site  # noqa: E402  (after the path setup above)

STAGES = ('dev', 'test')
# The builtin minimal profile seeded by cluster_service_configs.py: 1 CPU,
# 2 GiB, 5 GiB disk. The load test must not invent its own profile.
PROFILE_NAME = 'ubuntu-24.04'
PROFILE_CPU = '1'
PROFILE_MEMORY = '2Gi'
PROFILE_DISK_GIB = 5
# Sandboxes carry absolute expiry as a crash backstop; idle timeout is kept at
# the profile maximum so no environment stops mid-measurement.
MAX_LIFETIME_SECONDS = 14400
IDLE_TIMEOUT_SECONDS = 7200
CREDIT_GRANT = '1000000.000000'
MEMORY_SUFFIX = {'': Decimal(1), 'Ki': Decimal(1024), 'Mi': Decimal(1024) ** 2,
                 'Gi': Decimal(1024) ** 3, 'Ti': Decimal(1024) ** 4}


class LoadTestError(Exception):
    """A failed step; ``point`` names where the run stopped."""

    def __init__(self, point, message):
        super().__init__(f'{point}: {message}')
        self.point = point
        self.message = message


def parse_quantity(value, memory):
    """Kubernetes quantity -> Decimal (cores for cpu, bytes for memory)."""
    match = re.fullmatch(r'(\d+)(Ki|Mi|Gi|Ti|m?)', str(value))
    if not match:
        raise LoadTestError('precheck', 'unsupported quantity ' + repr(value))
    digits, suffix = match.group(1), match.group(2)
    amount = Decimal(digits)
    if memory:
        return amount * MEMORY_SUFFIX[suffix]
    return amount / 1000 if suffix == 'm' else amount


class ApiError(Exception):
    def __init__(self, status, body, path):
        detail = body
        code = None
        if isinstance(body, dict):
            code = body.get('diagnosticCode')
            detail = body.get('detail') or body.get('title') or body
        message = 'HTTP ' + str(status) + ' ' + path + (f' [{code}]' if code else '') + ': ' + str(detail)
        super().__init__(message)
        self.status = status
        self.code = code
        self.path = path


class Portal:
    """Portal API client with per-account password-grant tokens."""

    def __init__(self, base, issuer, discovery, ca_context):
        self.base = base.rstrip('/')
        self.issuer = issuer
        self.token_endpoint = discovery['token_endpoint']
        self.context = ca_context
        self._tokens = {}
        self._lock = threading.Lock()

    def _request(self, url, method, body=None, headers=None, form=False):
        data = None if body is None else (urllib.parse.urlencode(body) if form else json.dumps(body)).encode()
        merged = {**(headers or {}), 'Content-Type': 'application/x-www-form-urlencoded' if form else 'application/json'}
        request = urllib.request.Request(url, data=data, headers=merged, method=method)
        try:
            with urllib.request.urlopen(request, context=self.context, timeout=60) as response:
                raw = response.read(8 * 1024 * 1024)
                return response.status, (json.loads(raw) if raw else None)
        except urllib.error.HTTPError as error:
            raw = error.read(1024 * 1024)
            try:
                parsed = json.loads(raw) if raw else None
            except ValueError:
                parsed = raw.decode('utf-8', 'replace')
            return error.code, parsed

    def token_for(self, username, password, client):
        with self._lock:
            cached = self._tokens.get(username)
            if cached and cached[1] > time.monotonic():
                return cached[0]
        status, body = self._request(
            self.token_endpoint, 'POST',
            {'grant_type': 'password', 'client_id': client['clientId'],
             'client_secret': client['clientSecret'], 'username': username, 'password': password},
            form=True)
        if status != 200 or not isinstance(body, dict) or 'access_token' not in body:
            raise LoadTestError('login', username + ' could not obtain a token (HTTP ' + str(status) + ')')
        token = body['access_token']
        with self._lock:
            self._tokens[username] = (token, time.monotonic() + max(1, int(body.get('expires_in', 300)) - 30))
        return token

    def call(self, method, path, body=None, *, client, username, password, key=None, revision=None):
        if not path.startswith('/api/v1/'):
            raise ValueError('unexpected API path ' + path)
        token = self.token_for(username, password, client)
        headers = {'Authorization': 'Bearer ' + token}
        if key:
            headers['Idempotency-Key'] = key
        if revision is not None:
            headers['If-Match'] = str(revision)
        status, parsed = self._request(self.base + path, method, body, headers)
        if status not in (200, 201, 202):
            raise ApiError(status, parsed, method + ' ' + path)
        return parsed


class Cluster:
    """kubectl transport for secret reads and pod sampling."""

    def __init__(self, kubeconfig):
        self.kubeconfig = str(kubeconfig)

    def run(self, *argv):
        result = subprocess.run(['kubectl', '--kubeconfig', self.kubeconfig, *argv],
                                stdout=subprocess.PIPE, stderr=subprocess.PIPE, check=False)
        if result.returncode:
            raise LoadTestError('kubectl', ' '.join(argv[:4]) + ' failed: '
                                + result.stderr.decode('utf-8', 'replace').strip()[:400])
        return result.stdout

    def pods(self, namespace, selector):
        raw = self.run('-n', namespace, 'get', 'pods', '-l', selector, '-o', 'json')
        try:
            return json.loads(raw)
        except ValueError as error:
            raise LoadTestError('kubectl', 'get pods in ' + namespace + ' returned no JSON: ' + str(error)) from error


def classify_pending(pod):
    """(bucket, detail) for one Pending pod, from conditions and waiting states."""
    status = pod.get('status') or {}
    parts = []
    for condition in status.get('conditions') or []:
        parts.append('{} {} {}'.format(condition.get('type') or '', condition.get('reason') or '', condition.get('message') or ''))
    annotations = (pod.get('metadata') or {}).get('annotations') or {}
    for name, value in annotations.items():
        if 'kueue' in name.lower():
            parts.append('kueue ' + name + ' ' + str(value))
    for state in (status.get('containerStatuses') or []) + (status.get('initContainerStatuses') or []):
        waiting = (state.get('state') or {}).get('waiting') or {}
        if waiting:
            parts.append('waiting {} {}'.format(waiting.get('reason') or '', waiting.get('message') or ''))
    blob = ' '.join(parts).lower()
    detail = '; '.join(part.strip() for part in parts if part.strip())[:300]
    if 'kueue' in blob:
        return 'kueue_not_admitted', detail
    if 'insufficient cpu' in blob:
        return 'insufficient_cpu', detail
    if 'insufficient memory' in blob or 'out of memory' in blob:
        return 'insufficient_memory', detail
    if 'unbound persistentvolumeclaim' in blob or 'not bound' in blob or 'no persistent volumes available' in blob:
        return 'pvc_unbound', detail
    if 'imagepullbackoff' in blob or 'errimagepull' in blob:
        return 'image_pull', detail
    if 'unschedulable' in blob:
        return 'unschedulable_other', detail
    return 'other', detail


def sample_pods(cluster, namespace, selector):
    data = cluster.pods(namespace, selector)
    phases = Counter()
    reasons = Counter()
    reason_samples = {}
    pods = []
    for pod in data.get('items') or []:
        name = pod.get('metadata', {}).get('name', '?')
        resource_id = (pod.get('metadata', {}).get('labels') or {}).get('labweaver.io/resource-id')
        phase = pod.get('status', {}).get('phase', 'Unknown')
        phases[phase] += 1
        pods.append({'name': name, 'resourceId': resource_id, 'phase': phase})
        if phase == 'Pending':
            bucket, detail = classify_pending(pod)
            reasons[bucket] += 1
            reason_samples.setdefault(bucket, {'pod': name, 'detail': detail})
    running = [item['name'] for item in pods if item['phase'] == 'Running']
    return {'at': time.time(), 'phases': dict(phases), 'running': len(running),
            'runningPods': running, 'pods': pods, 'pendingReasons': dict(reasons),
            'reasonSamples': reason_samples}


def percentile(values, fraction):
    if not values:
        return None
    ordered = sorted(values)
    index = min(len(ordered) - 1, max(0, math.ceil(fraction * len(ordered)) - 1))
    return ordered[index]


def distribution(values):
    if not values:
        return {'count': 0, 'p50': None, 'p95': None, 'max': None}
    return {'count': len(values), 'p50': round(percentile(values, 0.50), 1),
            'p95': round(percentile(values, 0.95), 1), 'max': round(max(values), 1)}


def parse_args():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument('--stage', default='test', help='dev or test; prod is refused (default: test)')
    parser.add_argument('--environments', type=int, default=100, help='number of sandbox environments, one per account (default: 100)')
    parser.add_argument('--concurrency', type=int, default=20, help='parallel sandbox creations (default: 20)')
    parser.add_argument('--namespace-filter', default=None, help='substring the project namespace must contain (safety net for shared control nodes)')
    parser.add_argument('--json', default=None, metavar='PATH', help='write the full detail report to this path')
    parser.add_argument('--kubeconfig', default=None, help='cluster admin kubeconfig (default: $KUBECONFIG)')
    parser.add_argument('--bootstrap-vars', default=None, help='protected site file (default: $LABWEAVER_BOOTSTRAP_VARS)')
    parser.add_argument('--sample-interval', type=float, default=5.0, help='seconds between pod samples (default: 5)')
    parser.add_argument('--settle-timeout', type=float, default=1800.0, help='seconds to wait for the created batch to settle before releasing (default: 1800)')
    parser.add_argument('--drain-timeout', type=float, default=1800.0, help='seconds to wait for Pending pods to run after the release (default: 1800)')
    args = parser.parse_args()
    if args.stage == 'prod':
        parser.error('prod is refused: the load test only runs on dev or test')
    if args.stage not in STAGES:
        parser.error('--stage must be dev or test')
    if not 1 <= args.environments <= 1000:
        parser.error('--environments must be 1..1000')
    if not 1 <= args.concurrency <= 100:
        parser.error('--concurrency must be 1..100')
    if args.sample_interval <= 0:
        parser.error('--sample-interval must be positive')
    return args


def load_inputs(args):
    vars_path = Path(args.bootstrap_vars or os.environ.get('LABWEAVER_BOOTSTRAP_VARS', ''))
    if (not str(vars_path) or not vars_path.is_absolute() or vars_path.is_symlink()
            or not vars_path.is_file() or vars_path.stat().st_mode & 0o077):
        raise LoadTestError('precheck', 'LABWEAVER_BOOTSTRAP_VARS (or --bootstrap-vars) must be an absolute, regular, 0600 file outside the repository')
    site = Site(yaml.safe_load(vars_path.read_text()))
    kubeconfig = Path(args.kubeconfig or os.environ.get('KUBECONFIG', ''))
    if not str(kubeconfig) or not kubeconfig.is_absolute() or not kubeconfig.is_file():
        raise LoadTestError('precheck', 'KUBECONFIG (or --kubeconfig) must be an absolute path to the cluster admin kubeconfig')
    return site, kubeconfig


def load_auth(site, stage, cluster):
    ns = 'lw-' + stage
    raw = cluster.run('-n', ns, 'get', 'secret', 'lw-verification-auth', '-o', 'json')
    auth = json.loads(base64.b64decode(json.loads(raw)['data']['auth.json']))
    issuer = site.issuer(stage)
    if auth.get('issuer') != issuer:
        raise LoadTestError('precheck', 'verification issuer mismatch: secret says '
                           + str(auth.get('issuer')) + ', site says ' + issuer)
    ca_file = auth.get('caFile')
    context = ssl.create_default_context(cafile=ca_file) if ca_file else ssl.create_default_context()
    request = urllib.request.Request(issuer + '/.well-known/openid-configuration')
    try:
        with urllib.request.urlopen(request, context=context, timeout=30) as response:
            discovery = json.loads(response.read(1024 * 1024))
    except (urllib.error.URLError, OSError, ValueError) as error:
        raise LoadTestError('precheck', 'OIDC discovery failed at ' + issuer + ': ' + str(error)) from error
    if not isinstance(discovery, dict) or discovery.get('issuer') != issuer \
            or not str(discovery.get('token_endpoint', '')).startswith(issuer + '/'):
        raise LoadTestError('precheck', 'OIDC discovery escaped the configured realm ' + issuer)
    return Portal(site.portal_url(stage), issuer, discovery, context), auth


def get_or_create_project(portal, auth, stage, name):
    admin = {'client': auth['passwordClient'], 'username': auth['admin']['username'], 'password': auth['admin']['password']}
    page = portal.call('GET', '/api/v1/projects?limit=200', **admin)
    for project in (page or {}).get('items', []):
        if project.get('name') == name:
            return project, True
    created = portal.call('POST', '/api/v1/projects',
                          {'name': name, 'description': 'Capacity load test project (created by cluster-load-test.py)'},
                          key='lw:' + stage + ':loadtest:create-project', **admin)
    if not created or not created.get('id'):
        raise LoadTestError('project', 'project creation returned no id')
    return created, False


def ensure_project_limits(portal, auth, project_id, environments):
    admin = {'client': auth['passwordClient'], 'username': auth['admin']['username'], 'password': auth['admin']['password']}
    current = portal.call('GET', '/api/v1/admin/project-limits/' + project_id, **admin)
    revision = int((current or {}).get('revision') or 0)
    body = {'cpu': str(environments), 'memory': str(environments * 2) + 'Gi',
            'storageGiB': environments * PROFILE_DISK_GIB + 5, 'gpu': 0, 'vmCount': 0,
            'privilegedContainers': False}
    try:
        portal.call('PUT', '/api/v1/admin/project-limits/' + project_id, body, revision=revision, **admin)
    except ApiError as error:
        raise LoadTestError('limits', 'could not raise the project quota to ' + body['cpu'] + ' CPU / '
                           + body['memory'] + ' (' + str(error) + ')') from error
    effective = portal.call('GET', '/api/v1/admin/project-limits/' + project_id, **admin) or {}
    have_cpu = parse_quantity(effective.get('cpu', '0'), False)
    have_memory = parse_quantity(effective.get('memory', '0'), True)
    want_cpu = Decimal(environments)
    want_memory = Decimal(environments * 2) * MEMORY_SUFFIX['Gi']
    if have_cpu < want_cpu or have_memory < want_memory:
        raise LoadTestError('limits', 'effective quota is ' + str(effective.get('cpu')) + ' CPU / '
                           + str(effective.get('memory')) + ' memory; the run needs ' + str(want_cpu)
                           + ' CPU / ' + str(want_memory / MEMORY_SUFFIX['Gi']) + 'Gi and the platform will not grant more')
    return {'cpu': effective.get('cpu'), 'memory': effective.get('memory'),
            'storageGiB': effective.get('storageGiB'), 'revision': effective.get('revision'),
            'isDefault': effective.get('isDefault')}


def check_platform_pool(portal, auth, environments):
    admin = {'client': auth['passwordClient'], 'username': auth['admin']['username'], 'password': auth['admin']['password']}
    page = portal.call('GET', '/api/v1/pools', **admin) or {}
    pools = [pool for pool in page.get('items', []) if pool.get('kind') == 'platform']
    if not pools:
        raise LoadTestError('precheck', 'no platform pool is configured; the capacity ceiling is unknown and the run stops here')
    pool = pools[0]
    have_cpu = parse_quantity(pool.get('cpu', '0'), False)
    have_memory = parse_quantity(pool.get('memory', '0'), True)
    want_cpu = Decimal(environments)
    want_memory = Decimal(environments * 2) * MEMORY_SUFFIX['Gi']
    if have_cpu < want_cpu or have_memory < want_memory:
        raise LoadTestError('precheck', 'platform pool supplies ' + str(pool.get('cpu')) + ' CPU / '
                           + str(pool.get('memory')) + ' memory but the run needs ' + str(want_cpu) + ' CPU / '
                           + str(want_memory / MEMORY_SUFFIX['Gi'])
                           + 'Gi; raising the pool is a deployment decision, not a load-test action')
    return {'id': pool.get('id'), 'cpu': pool.get('cpu'), 'memory': pool.get('memory')}


def find_profile(portal, auth):
    admin = {'client': auth['passwordClient'], 'username': auth['admin']['username'], 'password': auth['admin']['password']}
    page = portal.call('GET', '/api/v1/sandbox-profiles?limit=200', **admin) or {}
    profiles = page.get('items', [])
    named = [profile for profile in profiles if profile.get('name') == PROFILE_NAME]
    if not named:
        named = [profile for profile in profiles
                 if profile.get('cpu') == PROFILE_CPU and profile.get('memory') == PROFILE_MEMORY]
        if not named:
            available = ', '.join(sorted(str(profile.get('name')) + ' (' + str(profile.get('cpu')) + '/' + str(profile.get('memory')) + ')'
                                         for profile in profiles)) or 'none'
            raise LoadTestError('precheck', 'no ' + PROFILE_NAME + ' profile and no profile with ' + PROFILE_CPU + '/' + PROFILE_MEMORY
                               + '; available: ' + available)
    profile = named[0]
    if profile.get('cpu') != PROFILE_CPU or profile.get('memory') != PROFILE_MEMORY:
        raise LoadTestError('precheck', 'profile ' + PROFILE_NAME + ' is ' + str(profile.get('cpu')) + '/' + str(profile.get('memory'))
                           + ' on this stage; the run needs ' + PROFILE_CPU + '/' + PROFILE_MEMORY + ' and will not patch profiles')
    return profile

def wait_operation(portal, admin, status_url, point):
    deadline = time.monotonic() + 120
    while time.monotonic() < deadline:
        status, body = portal._request(portal.base + status_url, 'GET', headers={
            'Authorization': 'Bearer ' + portal.token_for(admin['username'], admin['password'], admin['client'])})
        if status != 200:
            raise LoadTestError(point, 'operation poll failed (HTTP ' + str(status) + ')')
        state = str((body or {}).get('status', '')).lower()
        if state == 'succeeded':
            return body
        if state in ('failed', 'cancelled'):
            raise LoadTestError(point, 'operation ' + state + ': ' + json.dumps((body or {}).get('result'), default=str)[:300])
        time.sleep(1)
    raise LoadTestError(point, 'operation timed out after 120s')


def provision_accounts(portal, auth, project_id, environments, stage, run_id):
    """One distinct subject per environment; returns the credential list.

    Accounts are scoped to this run and created with ``temporaryPassword: false``:
    the verification accounts log in with a static password, and a fresh account
    whose Keycloak user still carries the UPDATE_PASSWORD required action cannot
    complete a password grant, so a temporary password would make the environment
    unusable. Run-scoped usernames keep reruns independent; the cleanup disables
    the accounts this run created."""
    admin = {'client': auth['passwordClient'], 'username': auth['admin']['username'], 'password': auth['admin']['password']}
    issuer = auth['issuer']
    accounts = []
    failures = []

    def operation_rows(operation):
        return ((operation.get('result') or {}).get('rows')) or []

    def revealed_password(operation, point):
        for row in operation_rows(operation):
            if row.get('temporaryPassword'):
                return row['temporaryPassword']
        raise LoadTestError(point, 'account operation succeeded but revealed no password')

    for existing in auth.get('users', [])[:environments]:
        accounts.append({'username': existing['username'], 'password': existing['password'], 'source': 'verification-secret'})
    wanted = environments - len(accounts)
    index = 0
    while len(accounts) < environments and wanted > 0:
        index += 1
        wanted -= 1
        username = 'lt-' + stage + '-' + run_id[-6:] + '-' + format(index, '03d')
        point = 'accounts/' + username
        try:
            created = portal.call('POST', '/api/v1/admin/accounts',
                                  {'username': username, 'displayName': 'Load test ' + username, 'role': 'student',
                                   'temporaryPassword': False},
                                  key='lw:' + stage + ':loadtest:account:' + username, **admin)
            operation = wait_operation(portal, admin, created['statusUrl'], point)
            password = revealed_password(operation, point)
            rows = operation_rows(operation)
            account_id = rows[0].get('accountId') if rows else None
            if not account_id:
                raise LoadTestError(point, 'create operation revealed no accountId')
            detail = portal.call('GET', '/api/v1/admin/accounts/' + account_id, **admin) or {}
            subject = detail.get('subject')
            if not subject:
                raise LoadTestError(point, 'account has no realm subject after provisioning')
            portal.call('POST', '/api/v1/projects/' + project_id + '/members',
                        {'issuer': issuer, 'subjectId': subject, 'role': 'editor'},
                        key='lw:' + stage + ':loadtest:member:' + username, **admin)
            accounts.append({'username': username, 'password': password, 'source': 'created'})
        except LoadTestError as error:
            failures.append({'point': error.point, 'message': error.message})
        except ApiError as error:
            failures.append({'point': point, 'message': str(error)})
    return accounts, failures


def fatal(args, report, point, message):
    """Write the partial report and fail with the first recorded failure points."""
    if args.json:
        Path(args.json).write_text(json.dumps(report, indent=1, default=str))
    detail = '; '.join(str(failure.get('point')) + ': ' + str(failure.get('message'))[:200]
                       for failure in (report.get('failures') or [])[:5])
    raise LoadTestError(point, message + ('; first failures: ' + detail if detail else ''))


def check_billing(portal, auth, project_id, stage):
    admin = {'client': auth['passwordClient'], 'username': auth['admin']['username'], 'password': auth['admin']['password']}
    settings = portal.call('GET', '/api/v1/admin/billing-settings', **admin) or {}
    if not settings.get('billingEnabled'):
        return {'applicable': False, 'reason': 'billing is disabled on this stage'}
    rates = portal.call('GET', '/api/v1/admin/rates?limit=5', **admin) or {}
    if not rates.get('items'):
        raise LoadTestError('billing', 'billing is enabled but no rate version is published; every creation would fail with rate_missing')
    portal.call('POST', '/api/v1/admin/credits/operations',
                {'kind': 'grant', 'projectId': project_id, 'amount': CREDIT_GRANT,
                 'reason': 'capacity load test funding'},
                key='lw:' + stage + ':loadtest:grant', **admin)
    return {'applicable': True, 'reason': 'billing enabled, rates published, project funded'}


def billing_snapshot(portal, auth, project_id):
    admin = {'client': auth['passwordClient'], 'username': auth['admin']['username'], 'password': auth['admin']['password']}
    account = portal.call('GET', '/api/v1/billing/projects/' + project_id + '/account', **admin) or {}
    entries = []
    cursor = None
    for _ in range(50):
        path = '/api/v1/billing/projects/' + project_id + '/entries?limit=200' + ('&cursor=' + urllib.parse.quote(cursor) if cursor else '')
        page = portal.call('GET', path, **admin) or {}
        entries.extend(page.get('items', []))
        cursor = page.get('nextCursor')
        if not cursor:
            break
    return {'account': account, 'entries': entries, 'at': time.time()}


def verify_credits(before, after, billing):
    result = {'applicable': bool(billing.get('applicable'))}
    if not result['applicable']:
        result['reason'] = billing.get('reason')
        return result
    old = {entry.get('id') for entry in before['entries']}
    new = [entry for entry in after['entries'] if entry.get('id') not in old]
    kinds = Counter(entry.get('kind') for entry in new)
    charge_ids = Counter(entry.get('chargeId') for entry in new if entry.get('kind') == 'charge' and entry.get('chargeId'))
    duplicates = [charge for charge, count in charge_ids.items() if count > 1]
    total = sum((Decimal(str(entry.get('amount', '0'))) for entry in new), Decimal(0))
    balance_before = Decimal(str((before['account'] or {}).get('balance', '0')))
    balance_after = Decimal(str((after['account'] or {}).get('balance', '0')))
    charges = sum((Decimal(str(entry.get('amount', '0'))) for entry in new if entry.get('kind') == 'charge'), Decimal(0))
    result.update({
        'newEntries': len(new), 'kinds': dict(kinds), 'newEntryTotal': str(total),
        'balanceBefore': str(balance_before), 'balanceAfter': str(balance_after),
        'balanceDeltaExpected': str(balance_before + total), 'balanceDeltaActual': str(balance_after),
        'chargeTotal': str(charges),
        'duplicateChargeIds': duplicates,
        'balanceArithmeticHolds': balance_after == balance_before + total,
        'noDoubleCharges': not duplicates,
    })
    return result


def create_one(portal, account, project_id, profile, run_id, index):
    body = {'externalSessionId': run_id + '-' + format(index, '04d'), 'projectId': project_id,
            'profile': profile['name'], 'maxLifetimeSeconds': MAX_LIFETIME_SECONDS,
            'idleTimeoutSeconds': IDLE_TIMEOUT_SECONDS, 'env': {'SLEEP': '1'}}
    started = time.time()
    for attempt in range(3):
        try:
            sandbox = portal.call('POST', '/api/v1/sandboxes', body,
                                  client=account['client'], username=account['username'],
                                  password=account['password'],
                                  key='lw:' + run_id + ':create:' + format(index, '04d'))
            return {'index': index, 'username': account['username'], 'sandboxId': sandbox.get('sandboxId'),
                    'resourceId': sandbox.get('resourceId'), 'status': sandbox.get('status'),
                    'tRequest': started, 'tCreateReturned': time.time()}
        except ApiError as error:
            if error.status >= 500 and attempt < 2:
                time.sleep(2 * (attempt + 1))
                continue
            return {'index': index, 'username': account['username'], 'sandboxId': None,
                    'status': 'failed', 'error': str(error), 'tRequest': started}
        except LoadTestError as error:
            return {'index': index, 'username': account['username'], 'sandboxId': None,
                    'status': 'failed', 'error': str(error), 'tRequest': started}
        except (urllib.error.URLError, OSError) as error:
            if attempt < 2:
                time.sleep(2 * (attempt + 1))
                continue
            return {'index': index, 'username': account['username'], 'sandboxId': None,
                    'status': 'failed', 'error': 'network: ' + str(error), 'tRequest': started}
    return {'index': index, 'username': account['username'], 'sandboxId': None,
            'status': 'failed', 'error': 'retries exhausted', 'tRequest': started}


def main():
    args = parse_args()
    stage = args.stage
    site, kubeconfig = load_inputs(args)
    cluster = Cluster(kubeconfig)
    portal, auth = load_auth(site, stage, cluster)
    admin = {'client': auth['passwordClient'], 'username': auth['admin']['username'], 'password': auth['admin']['password']}
    environments = args.environments
    run_id = 'lw-' + stage + '-loadtest-' + uuid.uuid4().hex[:12]
    report = {'runId': run_id, 'stage': stage, 'portal': site.portal_url(stage), 'startedAt': time.time(),
              'environments': environments, 'concurrency': args.concurrency, 'failures': []}

    project, reused = get_or_create_project(portal, auth, stage, 'lw-' + stage + '-loadtest')
    project_id = project['id']
    namespace = 'lw-' + stage + '-p-' + project_id.replace('-', '')
    if args.namespace_filter and args.namespace_filter not in namespace:
        raise LoadTestError('precheck', '--namespace-filter ' + repr(args.namespace_filter)
                           + ' does not match the load-test project namespace ' + namespace)
    report['project'] = {'id': project_id, 'name': project.get('name'), 'namespace': namespace, 'reused': reused}

    pool = check_platform_pool(portal, auth, environments)
    limits = ensure_project_limits(portal, auth, project_id, environments)
    profile = find_profile(portal, auth)
    billing = check_billing(portal, auth, project_id, stage)
    report['precheck'] = {'platformPool': pool, 'projectLimits': limits,
                          'profile': {'name': profile.get('name'), 'cpu': profile.get('cpu'), 'memory': profile.get('memory')},
                          'billing': billing}

    accounts, account_failures = provision_accounts(portal, auth, project_id, environments, stage, run_id)
    report['failures'].extend(account_failures)
    for account in accounts:
        account['client'] = auth['passwordClient']
    report['accounts'] = {'usable': len(accounts),
                          'fromVerificationSecret': sum(1 for account in accounts if account['source'] == 'verification-secret'),
                          'created': sum(1 for account in accounts if account['source'] == 'created')}
    if len(accounts) < environments:
        fatal(args, report, 'accounts', 'only ' + str(len(accounts)) + ' of ' + str(environments) + ' accounts are usable')

    before = billing_snapshot(portal, auth, project_id) if billing.get('applicable') else None

    # Creation phase: one sandbox per account, --concurrency at a time.
    print('creating ' + str(environments) + ' sandboxes (concurrency ' + str(args.concurrency) + ')...', flush=True)
    records = []
    with ThreadPoolExecutor(max_workers=args.concurrency) as pool_executor:
        futures = [pool_executor.submit(create_one, portal, account, project_id, profile, run_id, index)
                   for index, account in enumerate(accounts)]
        for future in as_completed(futures):
            record = future.result()
            records.append(record)
            if record.get('sandboxId'):
                print('  created ' + record['sandboxId'] + ' for ' + record['username'], flush=True)
            else:
                report['failures'].append({'point': 'create/' + record['username'], 'message': record.get('error', 'unknown')})
    records.sort(key=lambda record: record['index'])
    created = [record for record in records if record.get('sandboxId')]
    report['creation'] = {'requested': environments, 'succeeded': len(created),
                          'failed': environments - len(created), 'records': records}
    if not created:
        fatal(args, report, 'create', 'no sandbox could be created')

    # Sampling loop: pod phases, Pending reasons, Ready latency.
    selector = 'labweaver.io/project-id=' + project_id + ',labweaver.io/stage=' + stage
    samples = []
    pod_first_running = {}
    ready_at = {}
    ready_latencies = []
    by_sandbox = {record['sandboxId']: record for record in created}
    deadline = time.monotonic() + args.settle_timeout
    while time.monotonic() < deadline:
        sample = sample_pods(cluster, namespace, selector)
        samples.append({key: value for key, value in sample.items() if key not in ('runningPods', 'pods')})
        for name in sample['runningPods']:
            pod_first_running.setdefault(name, sample['at'])
        listing = portal.call('GET', '/api/v1/sandboxes?projectId=' + project_id + '&limit=200', **admin) or {}
        unsettled = set()
        for sandbox in listing.get('items', []):
            sandbox_id = sandbox.get('sandboxId')
            record = by_sandbox.get(sandbox_id)
            if record is None:
                continue
            if sandbox.get('resourceId'):
                record['resourceId'] = sandbox.get('resourceId')
            status = sandbox.get('status')
            if status == 'ready':
                if sandbox_id not in ready_at:
                    ready_at[sandbox_id] = time.time()
                    record['tReady'] = ready_at[sandbox_id]
                    record['latencySeconds'] = round(ready_at[sandbox_id] - record['tRequest'], 1)
                    ready_latencies.append(record['latencySeconds'])
            elif status == 'failed':
                record['status'] = 'failed'
                record['failure'] = sandbox.get('failure')
            else:
                unsettled.add(sandbox_id)
        print('  running=' + str(sample['running']) + ' pending=' + str(sample['phases'].get('Pending', 0))
              + ' ready=' + str(len(ready_at)) + '/' + str(len(created)), flush=True)
        if not unsettled:
            break
        time.sleep(args.sample_interval)
    report['sampling'] = {'intervalSeconds': args.sample_interval, 'samples': samples,
                          'maxRunning': max((sample['running'] for sample in samples), default=0),
                          'readyLatency': distribution(ready_latencies)}

    # Release phase: free half of the created environments (Ready first), then
    # time the pending ones until they reach Running.
    ready_records = sorted((record for record in created if record['sandboxId'] in ready_at),
                           key=lambda record: record['sandboxId'])
    release_target = max(1, len(ready_records) // 2)
    released = ready_records[:release_target]
    released_ids = {record['sandboxId'] for record in released}
    # Failed creations have no pod to drain; only live-but-not-Ready records can
    # become Runnning after capacity frees.
    pending_at_release = [record for record in created
                          if record.get('status') != 'failed'
                          and record['sandboxId'] not in released_ids and record['sandboxId'] not in ready_at]
    release_started = time.time()
    for record in released:
        try:
            portal.call('DELETE', '/api/v1/sandboxes/' + record['sandboxId'],
                        key='lw:' + run_id + ':delete:' + record['sandboxId'], **admin)
        except (ApiError, LoadTestError) as error:
            report['failures'].append({'point': 'release/' + record['sandboxId'], 'message': str(error)})
    report['release'] = {'target': release_target, 'released': len(released),
                         'readyAtRelease': len(ready_records), 'pendingAtRelease': len(pending_at_release),
                         'startedAt': release_started,
                         'note': 'fewer Ready environments than half existed; all Ready ones were released'
                         if len(released) < release_target else None}

    drain_deadline = time.monotonic() + args.drain_timeout
    drain_latencies = []
    drained = set()
    while time.monotonic() < drain_deadline and pending_at_release:
        sample = sample_pods(cluster, namespace, selector)
        samples.append({key: value for key, value in sample.items() if key not in ('runningPods', 'pods')})
        for name in sample['runningPods']:
            pod_first_running.setdefault(name, sample['at'])
        pod_by_resource = {item['resourceId']: item for item in sample['pods'] if item['resourceId']}
        remaining = []
        for record in pending_at_release:
            pod = pod_by_resource.get(record.get('resourceId'))
            if pod and pod['phase'] == 'Running':
                first = pod_first_running.setdefault(pod['name'], sample['at'])
                drain_latencies.append(max(0.0, first - release_started))
                drained.add(record['sandboxId'])
            else:
                remaining.append(record)
        pending_at_release = remaining
        if not pending_at_release:
            break
        time.sleep(args.sample_interval)
    report['release']['drainLatency'] = distribution(drain_latencies)
    report['release']['drained'] = len(drained)
    report['sampling']['samples'] = samples
    report['sampling']['maxRunning'] = max((sample['running'] for sample in samples), default=0)

    after = billing_snapshot(portal, auth, project_id) if billing.get('applicable') else None
    report['credits'] = verify_credits(before, after, billing) if before and after \
        else {'applicable': False, 'reason': 'no billing snapshots taken'}

    # Cleanup: delete everything still alive so the stage is left clean.
    listing = portal.call('GET', '/api/v1/sandboxes?projectId=' + project_id + '&limit=200', **admin) or {}
    cleanup = {'remaining': 0, 'deleted': 0, 'failed': 0, 'accountsDisabled': 0}
    for sandbox in listing.get('items', []):
        if sandbox.get('status') == 'deleted':
            continue
        cleanup['remaining'] += 1
        try:
            portal.call('DELETE', '/api/v1/sandboxes/' + sandbox['sandboxId'],
                        key='lw:' + run_id + ':cleanup:' + sandbox['sandboxId'], **admin)
            cleanup['deleted'] += 1
        except (ApiError, LoadTestError):
            cleanup['failed'] += 1
    requested = [account['username'] for account in accounts if account['source'] == 'created']
    if requested:
        try:
            accepted = portal.call('POST', '/api/v1/admin/accounts/disable',
                                   {'csv': '\n'.join(requested) + '\n'},
                                   key='lw:' + run_id + ':cleanup:accounts', **admin)
            operation = wait_operation(portal, admin, accepted['statusUrl'], 'cleanup/accounts')
            cleanup['accountsDisabled'] = len((operation.get('result') or {}).get('rows') or [])
        except (ApiError, LoadTestError) as error:
            cleanup['failed'] += 1
            report['failures'].append({'point': 'cleanup/accounts', 'message': str(error)})
    report['cleanup'] = cleanup
    report['finishedAt'] = time.time()

    print(render_summary(report))
    if args.json:
        Path(args.json).write_text(json.dumps(report, indent=1, default=str))
        print('detail written to ' + str(args.json))
    if report['failures'] or report['cleanup']['failed']:
        sys.exit(1)


def render_summary(report):
    lines = ['# Capacity load test ' + report['runId'], '']
    project = report.get('project', {})
    lines += ['- stage: **' + report['stage'] + '**  portal: ' + report['portal'],
              '- project: ' + str(project.get('name')) + ' (`' + str(project.get('namespace')) + '`, reused=' + str(project.get('reused')) + ')',
              '- environments: ' + str(report['environments']) + '  concurrency: ' + str(report['concurrency']),
              '- duration: ' + format_time(report.get('startedAt'), report.get('finishedAt'))]
    accounts = report.get('accounts')
    if accounts:
        lines += ['- accounts: ' + str(accounts['usable']) + ' usable ('
                  + str(accounts['fromVerificationSecret']) + ' from the verification secret, '
                  + str(accounts['created']) + ' created)']
    precheck = report.get('precheck')
    if precheck:
        pool = precheck.get('platformPool', {})
        limits = precheck.get('projectLimits', {})
        profile = precheck.get('profile', {})
        billing = precheck.get('billing', {})
        lines += ['', '## Precheck', '',
                  '- platform pool: ' + str(pool.get('cpu')) + ' CPU / ' + str(pool.get('memory')),
                  '- project quota: ' + str(limits.get('cpu')) + ' CPU / ' + str(limits.get('memory'))
                  + ' / ' + str(limits.get('storageGiB')) + 'GiB',
                  '- profile: ' + str(profile.get('name')) + ' (' + str(profile.get('cpu')) + ' CPU / ' + str(profile.get('memory')) + ')',
                  '- billing: ' + ('enabled, funded' if billing.get('applicable') else 'disabled (' + str(billing.get('reason')) + ')')]
    creation = report.get('creation')
    if creation:
        latency = report.get('sampling', {}).get('readyLatency', {})
        lines += ['', '## Creation', '',
                  '- succeeded: ' + str(creation['succeeded']) + '/' + str(creation['requested'])
                  + '  failed: ' + str(creation['failed']),
                  '- creation-to-Ready: p50 ' + fmt_seconds(latency.get('p50')) + ', p95 '
                  + fmt_seconds(latency.get('p95')) + ', max ' + fmt_seconds(latency.get('max'))]
    sampling = report.get('sampling')
    if sampling:
        lines += ['', '## Concurrency and Pending reasons', '',
                  '- max simultaneously Running: **' + str(sampling.get('maxRunning')) + '**',
                  '- pod samples: ' + str(len(sampling.get('samples', [])))]
        reasons = Counter()
        for sample in sampling.get('samples', []):
            for bucket, count in (sample.get('pendingReasons') or {}).items():
                reasons[bucket] += count
        if reasons:
            lines.append('- Pending reasons across samples: '
                         + ', '.join(bucket + '=' + str(count) for bucket, count in reasons.most_common()))
        else:
            lines.append('- no Pending pods observed')
    release = report.get('release')
    if release:
        drain = release.get('drainLatency') or {}
        lines += ['', '## Release and drain', '',
                  '- released: ' + str(release.get('released')) + ' (Ready at release: '
                  + str(release.get('readyAtRelease')) + ', still Pending: ' + str(release.get('pendingAtRelease')) + ')',
                  '- Pending-to-Running after release: p50 ' + fmt_seconds(drain.get('p50')) + ', p95 '
                  + fmt_seconds(drain.get('p95')) + ', max ' + fmt_seconds(drain.get('max'))
                  + ' (' + str(release.get('drained', 0)) + ' drained; sample granularity '
                  + str(report.get('sampling', {}).get('intervalSeconds')) + 's)']
    credits = report.get('credits')
    if credits:
        lines += ['', '## Credits', '']
        if credits.get('applicable'):
            lines += ['- new ledger entries: ' + str(credits.get('newEntries')) + ' ('
                      + ', '.join(kind + '=' + str(count) for kind, count in sorted((credits.get('kinds') or {}).items())) + ')',
                      '- balance: ' + str(credits.get('balanceBefore')) + ' -> ' + str(credits.get('balanceAfter'))
                      + ' (expected ' + str(credits.get('balanceDeltaExpected')) + ')',
                      '- arithmetic holds: **' + ('yes' if credits.get('balanceArithmeticHolds') else 'NO') + '**',
                      '- duplicate charge ids: **' + str(len(credits.get('duplicateChargeIds', []))) + '**',
                      '- verdict: ' + ('no double charges observed'
                                       if credits.get('noDoubleCharges') and credits.get('balanceArithmeticHolds')
                                       else 'ANOMALY -- inspect the JSON detail')]
        else:
            lines.append('- not applicable: ' + str(credits.get('reason')))
    cleanup = report.get('cleanup')
    if cleanup:
        lines += ['', '## Cleanup', '',
                  '- remaining sandboxes deleted: ' + str(cleanup.get('deleted'))
                  + ' (failed: ' + str(cleanup.get('failed')) + ')',
                  '- load-test accounts disabled: ' + str(cleanup.get('accountsDisabled', 0))]
    if report.get('failures'):
        lines += ['', '## Failures', '']
        for failure in report['failures'][:20]:
            lines.append('- **' + str(failure.get('point', '?')) + '**: ' + str(failure.get('message'))[:300])
        if len(report['failures']) > 20:
            lines.append('- … and ' + str(len(report['failures']) - 20) + ' more (see JSON)')
    return '\n'.join(lines)


def fmt_seconds(value):
    return 'n/a' if value is None else str(value) + 's'


def format_time(started, finished):
    if not started or not finished:
        return 'n/a'
    return format(round(finished - started, 1)) + 's'


if __name__ == '__main__':
    try:
        main()
    except LoadTestError as error:
        print('FAILED at ' + error.point + ': ' + error.message, file=sys.stderr)
        sys.exit(1)
    except ApiError as error:
        print('FAILED: ' + str(error), file=sys.stderr)
        sys.exit(1)
    except KeyboardInterrupt:
        print('interrupted', file=sys.stderr)
        sys.exit(130)
