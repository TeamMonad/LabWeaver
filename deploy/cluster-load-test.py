#!/usr/bin/env -S python3 -I
"""Capacity acceptance: one real account and one 1 CPU / 2 GiB sandbox per slot.

Run: python3 -I deploy/cluster-load-test.py --stage test --environments 100

Prerequisites (dev/test only):
* Absolute KUBECONFIG and protected LABWEAVER_BOOTSTRAP_VARS (0600 outside the
  checkout), kubectl, PyYAML, direct cluster/portal/issuer connectivity and TLS.
* lw-verification-auth with a working password client, consenting test admin
  and verification users. The admin must manage accounts, projects and Credits.
  Test users accept the published verification-stage policies via the portal.
* One exclusive run on the dedicated self-paying project. No other workloads,
  membership, rate, billing or quota edits during the run. The platform pool
  must support the requested CPU, memory and 5 GiB of storage per sandbox.
* Enabled ubuntu-24.04 profile, live workers, metering, billing enabled and
  effective container CPU, memory and storage rates, and a funded dedicated
  account. The tool never grants Credits or changes settings, rates or pools.
  Billing off still measures capacity but fails proof. Node pressure aborts
  admission or measurement, never cleanup.

Exit 0 requires every requested environment to reach API Ready with a Ready
Pod, successful drain of any capacity queue, verified cleanup and settled,
nonzero Credits reconciled to this run. Exit 1 denotes incomplete or failed
acceptance, 2 invalid arguments. Use --json with a new file for detailed evidence.
"""
import sys

sys.dont_write_bytecode = True

import argparse
import base64
import json
import math
import os
import re
import signal
import ssl
import subprocess
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
import uuid
from collections import Counter, defaultdict
from concurrent.futures import ThreadPoolExecutor, as_completed
from datetime import datetime
from decimal import Decimal, InvalidOperation, localcontext
from http.client import HTTPException
from pathlib import Path

import yaml

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / 'deploy'))
from cluster_site import load_file  # noqa: E402

PROFILE = {'name': 'ubuntu-24.04', 'cpu': '1', 'memory': '2Gi', 'diskGiB': 5}
LIMIT_FIELDS = ('cpu', 'memory', 'storageGiB', 'gpu', 'vmCount', 'privilegedContainers')
PROJECT_DESCRIPTION = 'Capacity load test project (created by cluster-load-test.py)'
METERS = {('vcpu_hour', 'container'): 1, ('gib_memory_hour', 'container'): 2,
          ('gib_storage_hour', 'volume'): PROFILE['diskGiB']}
HISTORY = ('usage', 'charges', 'entries')
CAPACITY = {'insufficient_cpu', 'insufficient_memory', 'insufficient_ephemeral_storage', 'too_many_pods'}
TRANSIENT_HTTP = (429, 502, 503, 504)


class LoadTestError(Exception):
    """Only controlled messages, never response bodies or user-supplied URLs."""


ERRORS = (LoadTestError, OSError, HTTPException, subprocess.TimeoutExpired, ValueError,
          KeyError, TypeError, InvalidOperation, yaml.YAMLError)


def message(error):
    return str(error) if isinstance(error, LoadTestError) else type(error).__name__


def require(condition, explanation):
    if not condition:
        raise LoadTestError(explanation)


def diagnostic(body):
    code = body.get('diagnosticCode') if isinstance(body, dict) else None
    return code if isinstance(code, str) and re.fullmatch('[a-z][a-z0-9_]{0,63}', code) else 'unspecified'


def identifier(value):
    require(isinstance(value, str) and str(uuid.UUID(value)) == value, 'invalid API object id')
    return value


class ApiError(LoadTestError):
    def __init__(self, status, body, route):
        super().__init__(f'{route}: HTTP {status} [{diagnostic(body)}]')
        self.status = status


class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, *args):
        return None


class Portal:
    def __init__(self, site, stage, auth):
        self.base = site.portal_url(stage).rstrip('/')
        self.issuer = site.issuer(stage)
        require(auth['issuer'] == self.issuer and self.issuer.startswith('https://')
                and self.base.startswith('https://'), 'invalid portal or verification issuer')
        context = ssl.create_default_context(cafile=auth.get('caFile'))
        self.http = urllib.request.build_opener(urllib.request.ProxyHandler({}), NoRedirect(),
                                                urllib.request.HTTPSHandler(context=context))
        self.client = auth['passwordClient']
        self.admin = auth['admin']
        self._tokens = {}
        self._lock = threading.Lock()
        discovery = self.request('GET', self.issuer + '/.well-known/openid-configuration', 'discovery')
        self.token_endpoint = discovery['token_endpoint']
        require(discovery['issuer'] == self.issuer and self.token_endpoint.startswith(self.issuer + '/'),
                'OIDC discovery escaped the configured realm')

    def request(self, method, url, route, body=None, headers=None, form=False):
        data = None if body is None else (urllib.parse.urlencode(body) if form else json.dumps(body)).encode()
        req = urllib.request.Request(url, data=data, headers=headers or {}, method=method)
        req.add_header('Content-Type', 'application/x-www-form-urlencoded' if form else 'application/json')
        try:
            with self.http.open(req, timeout=45) as response:
                return json.load(response)
        except urllib.error.HTTPError as error:
            with error:
                try:
                    detail = json.loads(error.read(65536))
                except ValueError:
                    detail = None
            raise ApiError(error.code, detail, route) from None

    def token(self, user):
        username = user['username']
        with self._lock:
            cached = self._tokens.get(username)
            if cached and cached[1] > time.monotonic():
                return cached[0]
        body = self.request('POST', self.token_endpoint, 'login', {
            'grant_type': 'password', 'client_id': self.client['clientId'],
            'client_secret': self.client['clientSecret'], 'username': username, 'password': user['password']
        }, form=True)
        token = body['access_token']
        with self._lock:
            self._tokens[username] = token, time.monotonic() + max(1, int(body['expires_in']) - 30)
        return token

    def get(self, path, *, user=None):
        return self.call('GET', path, user=user)

    def call(self, method, path, body=None, *, user=None, key=None, revision=None):
        require(path.startswith('/api/v1/'), 'invalid portal path')
        # Neither a cursor nor a subject in an API path belongs in diagnostics.
        route = method + ' ' + path.split('?')[0].split('/')[3]
        headers = {}
        if key:
            headers['Idempotency-Key'] = key
        if revision is not None:
            headers['If-Match'] = str(revision)
        for attempt in range(3):
            try:
                headers['Authorization'] = 'Bearer ' + self.token(self.admin if user is None else user)
                return self.request(method, self.base + path, route, body, headers)
            except ApiError as error:
                if error.status not in TRANSIENT_HTTP or attempt == 2 or not (key or method == 'GET'):
                    raise
            except (OSError, HTTPException):
                if attempt == 2 or not (key or method == 'GET'):
                    raise
            time.sleep(2 ** attempt)


def items(portal, path, *, limit=200, until=None):
    """Follow the entire keyset, or stop at a previously observed immutable head."""
    prefix = path + ('&' if '?' in path else '?') + f'limit={limit}'
    url = prefix
    cursors = set()
    while True:
        page = portal.get(url)
        require(isinstance(page, dict) and isinstance(page.get('items'), list) and 'nextCursor' in page,
                'incomplete API page')
        for row in page['items']:
            if until is not None and row['id'] == until:
                return
            yield row
        cursor = page['nextCursor']
        if cursor is None:
            require(until is None, 'billing history lost its baseline checkpoint')
            return
        require(page['items'] and isinstance(cursor, str) and cursor and cursor not in cursors,
                'invalid or cyclic page cursor')
        cursors.add(cursor)
        url = prefix + '&' + urllib.parse.urlencode({'cursor': cursor})


def require_healthy_nodes(nodes):
    require(nodes, 'no Kubernetes nodes visible')
    for node in nodes:
        conditions = {c['type']: c['status'] for c in node['status']['conditions']}
        require(conditions.get('Ready') == 'True', 'cluster node not Ready; refusing load')
        for condition in ('DiskPressure', 'MemoryPressure', 'PIDPressure'):
            require(conditions.get(condition) == 'False', f'{condition} present or unknown; refusing load')


class Cluster:
    def __init__(self, kubeconfig):
        self.kubeconfig = kubeconfig

    def get(self, namespace, kind, *args):
        result = subprocess.run(['kubectl', '--kubeconfig', self.kubeconfig, '--request-timeout=25s',
                                 '-n', namespace, 'get', kind, *args, '-o', 'json'],
                                stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, timeout=35, check=False)
        require(not result.returncode, f'kubectl get {kind} failed ({result.returncode})')
        return json.loads(result.stdout)

    def check_capacity(self, stage):
        require_healthy_nodes(self.get('lw-' + stage, 'nodes')['items'])

    def pods(self, namespace, project, stage):
        selector = f'labweaver.io/project-id={project},labweaver.io/stage={stage},labweaver.io/owner-service=sandbox'
        return self.get(namespace, 'pods', '-l', selector)['items']


def load_inputs(args):
    config = Path(args.bootstrap_vars or os.environ.get('LABWEAVER_BOOTSTRAP_VARS', ''))
    site = load_file(config)
    kubeconfig = Path(args.kubeconfig or os.environ.get('KUBECONFIG', ''))
    require(kubeconfig.is_absolute() and kubeconfig.is_file(), 'provide an absolute KUBECONFIG')
    cluster = Cluster(kubeconfig)
    secret = cluster.get('lw-' + args.stage, 'secret', 'lw-verification-auth')
    auth = json.loads(base64.b64decode(secret['data']['auth.json']))
    return Portal(site, args.stage, auth), cluster, auth['users']


def quantity(value, memory=False):
    units = {'': 1, 'm': Decimal('0.001')}
    if memory:
        units = {'': 1, 'k': 1000, 'K': 1000, 'M': 10**6, 'G': 10**9, 'T': 10**12,
                 'Ki': 2**10, 'Mi': 2**20, 'Gi': 2**30, 'Ti': 2**40}
    match = re.fullmatch(r'(\d+(?:\.\d+)?)([a-zA-Z]*)', value)
    require(match and match[2] in units, 'unsupported Kubernetes quantity')
    return Decimal(match[1]) * units[match[2]]


def limits_body(row):
    return {k: row[k] for k in LIMIT_FIELDS}


def required_limits(previous, count):
    body = limits_body(previous)
    if quantity(body['cpu']) < count:
        body['cpu'] = str(count)
    if quantity(body['memory'], True) < count * 2**31:
        body['memory'] = f'{count * 2}Gi'
    body['storageGiB'] = max(body['storageGiB'], PROFILE['diskGiB'] * count)
    return body


class ProjectQuota:
    def __init__(self, portal, project):
        self.portal = portal
        self.path = '/api/v1/admin/project-limits/' + project
        self.previous = portal.get(self.path)
        require(self.previous['projectId'] == project, 'quota belongs to another project')
        self.applied = None

    def raise_for(self, count):
        desired = required_limits(self.previous, count)
        if desired == limits_body(self.previous):
            return self.previous
        require(not self.previous['isDefault'], 'cannot restore inherited limits via PUT; reserve explicit project limits first')
        revision = self.previous['revision']
        # Track the intended revision before I/O, including a lost PUT response.
        self.applied = desired
        try:
            self.portal.call('PUT', self.path, desired, revision=revision)
        except ApiError as error:
            if error.status < 500:
                self.applied = None
            raise
        current = self.portal.get(self.path)
        require(current['revision'] == revision + 1 and limits_body(current) == desired,
                'effective project limits do not match this run')
        return current

    def restore(self):
        if self.applied is None:
            return
        current = self.portal.get(self.path)
        if current == self.previous:
            return
        require(current['revision'] == self.previous['revision'] + 1 and limits_body(current) == self.applied,
                'project limits changed concurrently; refusing to overwrite them')
        body = limits_body(self.previous)
        self.portal.call('PUT', self.path, body, revision=current['revision'])
        restored = self.portal.get(self.path)
        require(restored['revision'] == current['revision'] + 1 and limits_body(restored) == body,
                'project limit restoration not confirmed')


def account_operation(portal, receipt, action, username, account_id=None):
    operation = identifier(receipt['operationId'])
    path = '/api/v1/projects/operations/' + operation
    require(receipt['statusUrl'] == path, 'untrusted account operation URL')
    deadline = time.monotonic() + 180
    while True:
        result = portal.get(path)
        require(result['operationId'] == operation and result['action'] == action,
                'account operation identity mismatch')
        if result['status'] == 'succeeded':
            rows = result['result']['rows']
            require(len(rows) == 1 and rows[0]['username'] == username
                    and rows[0].get('accountId') == result['objectId']
                    and (account_id is None or account_id == result['objectId']),
                    'account operation returned a different account')
            require(rows[0]['status'] == 'accepted', f'{action} row rejected [{diagnostic(rows[0])}]')
            return rows[0]
        require(result['status'] in ('accepted', 'running'), f'{action} operation failed')
        require(time.monotonic() < deadline, f'{action} operation timed out')
        time.sleep(1)


def classify_pending(pod):
    """Capacity is a current negative scheduler decision, not pod metadata."""
    status = pod['status']
    for condition in status.get('conditions', []):
        if condition.get('type') != 'PodScheduled' or condition.get('status') != 'False':
            continue
        reason = condition.get('reason')
        detail = condition.get('message', '').lower()
        if reason == 'SchedulingGated':
            return 'scheduling_gated'
        if reason == 'Unschedulable':
            if re.search(r'unbound (?:immediate )?persistentvolumeclaim', detail) or 'no persistent volumes available' in detail:
                return 'pvc_unbound'
            for text, bucket in (('insufficient cpu', 'insufficient_cpu'),
                                 ('insufficient memory', 'insufficient_memory'),
                                 ('insufficient ephemeral-storage', 'insufficient_ephemeral_storage'),
                                 ('too many pods', 'too_many_pods')):
                if text in detail:
                    return bucket
            return 'unschedulable_other'
    for key in ('containerStatuses', 'initContainerStatuses'):
        for container in status.get(key, []):
            reason = container.get('state', {}).get('waiting', {}).get('reason')
            if reason in ('ImagePullBackOff', 'ErrImagePull'):
                return 'image_pull'
    return 'other'


def pod_states(pods, owners):
    states = {}
    for pod in pods:
        labels = pod['metadata']['labels']
        rid = labels.get('labweaver.io/resource-id')
        if rid not in owners:
            continue
        require(owners[rid] == labels.get('labweaver.io/owner-id') and rid not in states,
                'ambiguous Pod ownership for a run resource')
        phase = pod['status'].get('phase', 'Unknown')
        if pod['metadata'].get('deletionTimestamp'):
            phase = 'Terminating'
        ready = phase == 'Running' and any(c['type'] == 'Ready' and c['status'] == 'True'
                                           for c in pod['status'].get('conditions', []))
        if ready:
            runtime = [c for c in pod['spec']['containers'] if c['name'] == 'runtime']
            require(len(runtime) == 1, 'expected one sandbox runtime container')
            for field in ('requests', 'limits'):
                allocation = runtime[0]['resources'][field]
                require(quantity(allocation['cpu']) == 1 and quantity(allocation['memory'], True) == 2**31,
                        'actual sandbox runtime allocation differs from 1 CPU / 2Gi')
        states[rid] = (phase, ready, classify_pending(pod) if phase == 'Pending' else None)
    return states


def distribution(values):
    ordered = sorted(values)
    def percentile(fraction):
        return ordered[math.ceil(fraction * len(ordered)) - 1] if ordered else None
    return {'count': len(ordered), 'p50': percentile(.50), 'p95': percentile(.95), 'max': percentile(1)}


def release_count(ready, pending):
    # Same-sized slots. For queues larger than the entire Ready cohort, drain
    # in successive waves using the newly Ready environments as the next donors.
    return min(ready, max((ready + 1) // 2, pending))


def observe(records, rows, pods, now, released_at):
    """Advance only from fresh, correlated API and Pod observations."""
    owners = {}
    for record in records:
        sid = record['sandboxId']
        row = rows.get(sid)
        deleting = 'deleteStatus' in record
        key = 'deleteStatus' if deleting else 'status'
        record[key] = 'missing' if row is None else row['status']
        if row is None:
            continue
        rid = row.get('resourceId')
        if rid is None and deleting:
            # Deletion may clear the binding. Still wait for the last known
            # Pod to disappear instead of mistaking an omitted field for proof.
            rid = record.get('resourceId')
        if rid is not None:
            require(not record.get('resourceId') or record['resourceId'] == rid, 'sandbox changed resource identity')
            require(rid not in owners, 'multiple sandboxes share one resource')
            owners[identifier(rid)] = sid
            record['resourceId'] = rid
    states = pod_states(pods, owners)
    ready, blocked, failed = [], [], []
    deleting = 0
    phases, reasons = Counter(), Counter()
    for record in records:
        phase, pod_ready, reason = states.get(record.get('resourceId'), ('Absent', False, None))
        phases[phase] += 1
        if 'deleteStatus' in record:
            if record['deleteStatus'] == 'deleted' and phase == 'Absent':
                record.setdefault('tDeleted', now)
                record['releaseConfirmed'] = True
            elif record['deleteStatus'] in ('deleting', 'deleted'):
                deleting += 1
            else:
                failed.append((record, 'release did not enter deletion or record missing'))
            continue
        record['podPhase'] = phase
        record['podReady'] = pod_ready
        record['pendingReason'] = reason
        status = record['status']
        if status == 'ready' and rows[record['sandboxId']].get('resourceId') is None:
            failed.append((record, 'Ready sandbox has no resourceId'))
            continue
        if status not in ('creating', 'ready') or phase in ('Failed', 'Succeeded'):
            failure = rows.get(record['sandboxId'], {}).get('failure')
            failed.append((record, f'sandbox={status}, pod={phase} [{diagnostic(failure)}]'))
            continue
        if released_at is not None and 'reasonAtRelease' in record and phase == 'Running':
            record.setdefault('drainRunningSeconds', round(now - released_at, 2))
        if status == 'ready' and pod_ready:
            if 'tReady' not in record:
                record['tReady'] = now
                record['latencySeconds'] = round(now - record['tRequest'], 2)
                if 'reasonAtRelease' in record:
                    record['drainReadySeconds'] = round(now - released_at, 2)
            ready.append(record)
        elif 'tReady' in record:
            failed.append((record, 'lost Ready before release'))
        elif reason:
            reasons[reason] += 1
            if reason in CAPACITY:
                blocked.append(record)
    sample = {'at': now, 'phases': dict(phases), 'running': phases['Running'], 'ready': len(ready),
              'pendingReasons': dict(reasons), 'deleting': deleting, 'capacityBlocked': len(blocked)}
    return sample, ready, blocked, failed


def decimal(value):
    amount = Decimal(value)
    require(amount.is_finite(), 'non-finite accounting value')
    return amount


def timestamp(value):
    # Python 3.10 fromisoformat accepts only 3- or 6-digit fractions; pad or
    # truncate to microseconds, as cluster_headscale_drill already does for
    # over-long fractions. fromisoformat keeps strict ISO validation.
    normalized = re.sub(r'\.(\d+)', lambda m: '.' + m.group(1).ljust(6, '0')[:6], value, count=1)
    parsed = datetime.fromisoformat(normalized.replace('Z', '+00:00'))
    require(parsed.tzinfo is not None, 'billing timestamp missing timezone')
    return parsed


def millis_between(start, end):
    duration = end - start
    return (duration.days * 86400 + duration.seconds) * 1000 + duration.microseconds // 1000


def truncate_hours(numerator):
    # Allocated units or Credits times milliseconds, truncated to six places.
    return (numerator * 1_000_000 // 3_600_000) / 1_000_000


def billing_snapshot(portal, project, heads=None):
    """Fence all three paginated histories with the account revision."""
    base = '/api/v1/billing/projects/' + project + '/'
    account = portal.get(base + 'account')
    require(account['projectId'] == project, 'wrong Credits account')
    snapshot = {'account': account}
    for kind in HISTORY:
        path = base + kind
        if heads is None:
            head = next(items(portal, path, limit=1), None)
            snapshot[kind] = identifier(head['id']) if head else None
        else:
            rows = {}
            for row in items(portal, path, until=heads[kind]):
                rid = identifier(row['id'])
                require(rid not in rows, f'duplicate {kind} row id')
                require(row['projectId'] == project == row['billingProjectId'], 'unexpected Credits project binding')
                if kind == 'usage':
                    require(row.get('resourceId'), 'usage interval missing resourceId')
                rows[rid] = row
            snapshot[kind] = rows
    if portal.get(base + 'account') == account:
        return snapshot
    return None


def stable_snapshot(portal, project, args, stop, report, heads=None, resources=None):
    deadline = time.monotonic() + args.billing_timeout
    previous = None
    while True:
        require(not stop.is_set(), 'interrupted')
        current = billing_snapshot(portal, project, heads)
        if current is not None:
            complete = True
            if heads is not None:
                usage = current['usage'].values()
                unsettled = sum(u['settled'] is not True and u['measurementStatus'] == 'known' for u in usage)
                unknown = sum(u['measurementStatus'] == 'measurement_unknown' for u in usage)
                seen = {(u['resourceId'], u['meter'], u['resourceClass']) for u in usage
                        if u['measurementStatus'] == 'known'}
                missing = [(rid, *meter) for rid in sorted(resources) for meter in METERS if (rid, *meter) not in seen]
                report.update({'unsettled': unsettled, 'unknownUnbilledIntervals': unknown, 'missingMeters': missing,
                               'usageIntervals': len(usage), 'charges': len(current['charges']),
                               'newEntries': len(current['entries'])})
                complete = not unsettled and not missing
            if complete and current == previous:
                return current
        remaining = deadline - time.monotonic()
        require(remaining > 0, 'no stable, complete settlement snapshot before billing timeout')
        previous = current
        stop.wait(min(remaining, args.sample_interval))


def usage_identity(row):
    # PostgreSQL stores an i64 starting at zero. Project history currently
    # serializes it as text; a numeric JSON representation is the same key.
    sequence = row.get('sequence')
    if isinstance(sequence, str) and re.fullmatch(r'0|[1-9][0-9]{0,18}', sequence):
        sequence = int(sequence)
    require(type(sequence) is int and 0 <= sequence < 2**63, 'missing or invalid usage sequence')
    fields = (row.get('resourceUid'), row.get('incarnation'), row.get('meter'), row.get('resourceClass'))
    require(all(isinstance(value, str) and value.strip() for value in fields), 'missing native usage identity')
    return (*fields, sequence)


def verify_credits(before, after, resources, rates):
    """Reconcile native usage → interval slices → charges → debits → account.

    The store carries sub-microcredit fractions per resource/meter/class, not
    per slice. Compute the exact total first, then truncate once per such key.
    """
    usage, charges, entries = (after[k] for k in HISTORY)
    require(resources and usage and charges and entries, 'no real usage, charges or ledger debits')
    native = set()
    spans = defaultdict(list)
    slices = defaultdict(list)
    amounts = Counter()
    numerators = Counter()
    for uid, row in usage.items():
        rid = row.get('resourceId')
        require(rid and rid in resources, 'missing resourceId or unrelated usage on the dedicated project')
        identity = usage_identity(row)
        require(identity not in native, 'duplicate native usage identity')
        native.add(identity)
        key = (rid, row['meter'], row['resourceClass'])
        start, end = timestamp(row['startsAt']), timestamp(row['endsAt'])
        require(start < end, 'nonpositive usage interval')
        if row['measurementStatus'] == 'measurement_unknown':
            # Unobserved shutdown gaps must be disclosed and unbilled. They
            # never count towards the per-resource proof of real consumption.
            require(row['settled'] is False and row['allocated'] is None and row['quantity'] is None,
                    'unknown measurement contains a settlement or allocation')
            continue
        require(row['settled'] is True and row['measurementStatus'] == 'known', 'unsettled usage')
        require(key[1:] in METERS and decimal(row['allocated']) == METERS[key[1:]],
                'billed allocation differs from sandbox profile')
        require(decimal(row['quantity']) == truncate_hours(decimal(row['allocated']) * millis_between(start, end)),
                'metered quantity does not match allocation and duration')
        spans[key].append((start, end))
    for rid in resources:
        for meter in METERS:
            require((rid, *meter) in spans, 'missing ' + meter[0] + ' usage for ' + rid)
    for intervals in spans.values():
        intervals.sort()
        require(all(left[1] <= right[0] for left, right in zip(intervals, intervals[1:])),
                'overlapping usage intervals for one resource meter')
    for charge in charges.values():
        uid = charge['intervalId']
        require(uid in usage, 'charge not linked to a run interval')
        row = usage[uid]
        require(row['measurementStatus'] == 'known', 'charge on an unknown measurement')
        key = (row['resourceId'], row['meter'], row['resourceClass'])
        start, end = timestamp(charge['startsAt']), timestamp(charge['endsAt'])
        require(start < end and decimal(charge['allocated']) == decimal(row['allocated']),
                'invalid charge duration or allocation')
        slices[uid].append((start, end))
        rate = rates.get(charge['rateVersionId'])
        require(rate and (rate['meter'], rate['resourceClass']) == key[1:]
                and timestamp(rate['effectiveFrom']) <= start
                and (not rate.get('effectiveUntil') or end <= timestamp(rate['effectiveUntil'])),
                'charge references an invalid rate version')
        amount = decimal(charge['amount'])
        require(amount >= 0, 'negative charge')
        amounts[key] += amount
        numerators[key] += decimal(rate['creditsPerUnit']) * decimal(row['allocated']) * millis_between(start, end)
    for uid, row in usage.items():
        if row['measurementStatus'] != 'known':
            continue
        cursor = timestamp(row['startsAt'])
        require(uid in slices, 'settled interval has no charge')
        for start, end in sorted(slices[uid]):
            require(start == cursor, 'duplicate, overlapping or missing charge slice')
            cursor = end
        require(cursor == timestamp(row['endsAt']), 'charge slices do not cover usage')
    totals = Counter()
    for key, total in amounts.items():
        require(total == truncate_hours(numerators[key]),
                'charged amount differs from metered duration at published rates')
        totals[key[0]] += total
    require(all(totals[rid] > 0 for rid in resources), 'missing nonzero consumption for a run resource')
    debits = set()
    for entry in entries.values():
        cid = entry['chargeId']
        require(entry['kind'] == 'charge' and cid in charges, 'unrelated ledger mutation or missing charge id')
        require(cid not in debits, 'duplicate charge debit: ' + cid)
        require(decimal(entry['amount']) == -decimal(charges[cid]['amount']), 'ledger debit differs from charge')
        debits.add(cid)
    require(debits == charges.keys(), 'missing ledger debit for a charge')
    spent = sum(totals.values())
    start, end = before['account'], after['account']
    require(decimal(start['balance']) - decimal(end['balance']) == spent
            and decimal(end['spent']) - decimal(start['spent']) == spent
            and end['revision'] - start['revision'] == len(entries), 'balance, spent or revision delta mismatch')
    return {'verified': True, 'balanceBefore': start['balance'], 'balanceAfter': end['balance'],
            'spentBefore': start['spent'], 'spentAfter': end['spent'], 'chargeTotal': str(spent),
            'revisionBefore': start['revision'], 'revisionAfter': end['revision'],
            'chargedResources': len(totals), 'perResource': {k: str(v) for k, v in totals.items()},
            'balanceArithmeticHolds': True, 'noDoubleCharges': True}


class Run:
    def __init__(self, args, report, stop):
        self.args, self.report, self.stop = args, report, stop
        self.run_id = report['runId']
        self.accounts = []
        self.records = report['creation']['records']
        self.cleanup = report['cleanup']
        self.quota = self.before = None
        self.point = 'inputs'

    def fail(self, point, reason):
        self.report['failures'].append({'point': point, 'message': reason})
        if point.startswith('cleanup/'):
            self.cleanup['failed'] += 1

    def check_stop(self):
        require(not self.stop.is_set(), 'interrupted')

    def parallel(self, point, rows, action, workers=None):
        with ThreadPoolExecutor(max_workers=workers or self.args.concurrency) as pool:
            jobs = {pool.submit(action, row): row for row in rows}
            for job in as_completed(jobs):
                try:
                    job.result()
                except ERRORS as error:
                    row = jobs[job]
                    if point == 'create':
                        row.update(status='failed', error=message(error))
                    self.fail(f"{point}/{row['index']}", message(error))

    def precheck(self):
        self.portal, self.cluster, users = load_inputs(self.args)
        self.point = 'precheck'
        self.cluster.check_capacity(self.args.stage)
        admin = self.portal.call('GET', '/api/v1/me')
        self.admin_subject = admin['subject']
        require(admin['issuer'] == self.portal.issuer and admin['consent']['accepted'] is True,
                'verification admin must accept current policies before running')
        pools = [p for p in items(self.portal, '/api/v1/pools') if p['kind'] == 'platform']
        require(len(pools) == 1, 'exactly one platform pool is required')
        pool = pools[0]
        count = self.args.environments
        self.report['platformPool'] = {k: pool[k] for k in ('id', 'cpu', 'memory', 'storageGib')}
        require(quantity(pool['cpu']) >= count and quantity(pool['memory'], True) >= count * 2**31
                and pool['storageGib'] >= PROFILE['diskGiB'] * count,
                'platform pool cannot supply the requested CPU, memory or disk; refusing to widen it')
        self.profile = self.portal.call('GET', '/api/v1/sandbox-profiles/' + PROFILE['name'])
        require(self.profile['enabled'] is True and all(self.profile[k] == v for k, v in PROFILE.items())
                and not self.profile.get('gpu'), 'expected enabled 1 CPU / 2Gi / 5Gi ubuntu-24.04 profile')
        self.check_stop()
        self.point = 'project'
        # Replay the original create receipt under the verification admin's
        # scope. Never acquire an arbitrary project by its display name.
        stage = self.args.stage
        name = 'lw-' + stage + '-loadtest'
        receipt = self.portal.call('POST', '/api/v1/projects', {'name': name, 'description': PROJECT_DESCRIPTION},
                                   key='lw:' + stage + ':loadtest:create-project')
        self.project = identifier(receipt['id'])
        self.project_path = '/api/v1/projects/' + self.project
        project = self.portal.call('GET', self.project_path)
        require(project['id'] == self.project == project['billingProjectId'] and not project['organizationId']
                and not project['hidden'] and project['name'] == name and project['description'] == PROJECT_DESCRIPTION,
                'refusing non-dedicated or externally billed project')
        self.namespace = f"lw-{stage}-p-{self.project.replace('-', '')}"
        require(not self.args.namespace_filter or self.args.namespace_filter in self.namespace,
                'project namespace failed --namespace-filter')
        self.report['project'] = {'id': self.project, 'namespace': self.namespace, 'profile': PROFILE}
        self.members = {(m['issuer'], m['subjectId']): m for m in items(self.portal, self.project_path + '/members')}
        require(self.members.get((admin['issuer'], admin['subject']), {}).get('role') == 'owner',
                'verification admin is not the dedicated project owner')
        self.sandboxes = '/api/v1/sandboxes?projectId=' + self.project
        for path in (self.sandboxes, '/api/v1/resources?projectId=' + self.project):
            require(all(r['status'] == 'deleted' for r in items(self.portal, path)),
                    'dedicated project has non-deleted workloads; refusing concurrent use')
        self.check_stop()
        self.point = 'billing/settings'
        self.settings = self.portal.call('GET', '/api/v1/admin/billing-settings')
        enabled = self.settings['billingEnabled'] is True
        self.report['credits'].update(applicable=enabled, settingsVersion=self.settings['version'])
        if not enabled:
            self.report['credits']['reason'] = 'billing disabled: missing real Credits evidence'
            self.fail(self.point, self.report['credits']['reason'])
        else:
            account = self.portal.call('GET', f'/api/v1/billing/projects/{self.project}/account')
            require(decimal(account['balance']) > 0, 'dedicated Credits account must be funded before admission')
        self.point = 'limits'
        self.quota = ProjectQuota(self.portal, self.project)
        self.report['limitsBefore'] = self.quota.previous
        self.report['limitsDuring'] = self.quota.raise_for(count)
        for i in range(count):
            existing = i < len(users)
            user = users[i] if existing else {'username': f'lt-{self.run_id}-{i:04d}'}
            self.accounts.append({'index': i, 'user': user, 'existing': existing})

    def request_account(self, account):
        index = account['index']
        account['accountRequested'] = True
        account['receipt'] = self.portal.call('POST', '/api/v1/admin/accounts', {
            'username': account['user']['username'], 'displayName': f'Capacity slot {index}', 'role': 'student',
            'temporaryPassword': False}, key=f'{self.run_id}:account:{index}')

    def add_member(self, account):
        issuer, subject = self.portal.issuer, account['subject']
        account['memberRequested'] = True
        member = self.portal.call('POST', self.project_path + '/members',
                                  {'issuer': issuer, 'subjectId': subject, 'role': 'editor'},
                                  key=f"{self.run_id}:member:{account['index']}")
        require(member['projectId'] == self.project and member['issuer'] == issuer
                and member['subjectId'] == subject and member['role'] == 'editor', 'member receipt mismatch')
        account['membership'] = identifier(member['id'])

    def provision(self, account):
        self.check_stop()
        user = account['user']
        if not account['existing']:
            self.request_account(account)
            row = account_operation(self.portal, account['receipt'], 'createAccount', user['username'])
            account['id'] = identifier(row['accountId'])
            user['password'] = row['temporaryPassword']
            detail = self.portal.call('GET', '/api/v1/admin/accounts/' + account['id'])
            require(detail['id'] == account['id'] and detail['status'] == 'active'
                    and detail['issuer'] == self.portal.issuer and detail['username'] == user['username'],
                    'new account is not active in the requested realm')
            account['subject'] = detail['subject']
        self.check_stop()
        me = self.portal.call('GET', '/api/v1/me', user=user)
        issuer, subject = me['issuer'], me['subject']
        require(issuer == self.portal.issuer and subject and subject != self.admin_subject and me['accountStatus'] == 'active'
                and account.get('subject', subject) == subject, 'unexpected login principal')
        account['subject'] = subject
        consent = me['consent']
        if not consent['accepted']:
            accepted = self.portal.call('POST', '/api/v1/policies/accept',
                                        {k: consent[k] for k in ('terms', 'privacy')}, user=user)
            require(accepted['accepted'] is True, 'test account policy consent not recorded')
        if (issuer, subject) not in self.members:
            self.check_stop()
            self.add_member(account)
        project = self.portal.call('GET', self.project_path, user=user)
        require(project['id'] == self.project == project['billingProjectId']
                and project['access']['role'] in ('editor', 'owner'), 'test user lacks project editor access')
        account['usable'] = True

    def identify(self, record, row):
        require(row['projectId'] == self.project and row['issuer'] == self.portal.issuer
                and row['subjectId'] == self.accounts[record['index']]['subject']
                and row['externalSessionId'] == record['externalSessionId']
                and (not record.get('sandboxId') or record['sandboxId'] == row['sandboxId']),
                'sandbox does not match this run and subject')
        record['sandboxId'] = identifier(row['sandboxId'])

    def create(self, record):
        self.check_stop()
        idx = record['index']
        body = {'externalSessionId': record['externalSessionId'], 'projectId': self.project,
                'profile': PROFILE['name'], 'maxLifetimeSeconds': min(14400, self.profile['lifetimeMaxSeconds']),
                'idleTimeoutSeconds': min(7200, self.profile['idleMaxSeconds']), 'env': {'SLEEP': '1'}}
        record['tRequest'] = time.time()
        row = self.portal.call('POST', '/api/v1/sandboxes', body, user=self.accounts[idx]['user'],
                               key=f'{self.run_id}:create:{idx}')
        record['tCreateReturned'] = time.time()
        self.identify(record, row)
        require(row['effectiveProfile']['revision'] == self.profile['revision']
                and all(row['effectiveProfile'][k] == v for k, v in PROFILE.items()), 'effective profile mismatch')
        record.update(accepted=True, status=row['status'], resourceId=row.get('resourceId'))

    def listing(self, records):
        wanted = {r['externalSessionId']: r for r in records}
        rows = {}
        for row in items(self.portal, self.sandboxes):
            record = wanted.get(row['externalSessionId'])
            if record is None:
                continue
            self.identify(record, row)
            require(row['sandboxId'] not in rows, 'duplicate sandbox on paginated listing')
            rows[row['sandboxId']] = row
        return rows

    def pods(self):
        return self.cluster.pods(self.namespace, self.project, self.args.stage)

    def delete(self, record):
        sid = record['sandboxId']
        self.portal.call('DELETE', '/api/v1/sandboxes/' + sid, key=f'{self.run_id}:delete:{sid}')
        record['deleteStatus'] = 'requested'

    def measure(self, records):
        args = self.args
        release, sampling = self.report['release'], self.report['sampling']
        deadline = time.monotonic() + args.settle_timeout
        last_progress = time.monotonic()
        last_state = previous_queue = None
        while True:
            self.check_stop()
            self.cluster.check_capacity(args.stage)
            rows = self.listing(records)
            pods = self.pods()
            now = time.time()
            sample, ready, blocked, failed = observe(records, rows, pods, now, release.get('startedAt'))
            sampling['samples'].append(sample)
            print(f"  Running={sample['running']} Ready={len(ready)} Pending={sample['phases'].get('Pending', 0)} "
                  f"resource-wait={len(blocked)} deleting={sample['deleting']}", flush=True)
            for record, reason in failed:
                record['error'] = reason
                self.fail(f"{self.point}/{record['index']}", reason)
            if failed:
                return
            active = sum('deleteStatus' not in r for r in records)
            state = (len(ready), len(blocked), sample['deleting'], sample['running'],
                     sum(bool(r.get('resourceId')) for r in records), sample['phases'], sample['pendingReasons'])
            if state != last_state:
                last_progress, last_state = time.monotonic(), state
            require(time.monotonic() < deadline, f'{self.point} deadline exceeded')
            require(time.monotonic() - last_progress < args.stall_timeout, 'no scheduling or deletion progress')
            queue = frozenset(r['sandboxId'] for r in blocked)
            settled = not sample['deleting'] and len(ready) + len(blocked) == active
            # Give a newly Ready container an observation interval before
            # removing it. Never count this delay itself as proof of usage.
            mature = not self.before or all(now - r['tReady'] >= args.min_ready_seconds for r in ready)
            if settled and mature and (not queue or queue == previous_queue):
                require(ready or not blocked, 'all remaining slots resource-blocked; no Ready donor exists')
                if 'startedAt' in release and not blocked:
                    return
                target = release_count(len(ready), len(blocked))
                if 'startedAt' not in release:
                    release.update(startedAt=now, readyAtRelease=len(ready), pendingAtRelease=len(blocked))
                    for record in blocked:
                        record['reasonAtRelease'] = record['pendingReason']
                    self.point = 'drain'
                    deadline = time.monotonic() + args.drain_timeout
                donors = ready[:target]
                release['waves'].append({'at': now, 'pending': len(blocked),
                                         'sandboxIds': [r['sandboxId'] for r in donors]})
                self.check_stop()
                self.parallel('release', donors, self.delete)
                if any('deleteStatus' not in r for r in donors):
                    return
                previous_queue = None
            else:
                previous_queue = queue if settled else None
            self.stop.wait(args.sample_interval)

    def workload(self):
        self.precheck()
        self.point = 'accounts'
        self.parallel('accounts', self.accounts, self.provision, min(6, self.args.concurrency))
        self.check_stop()
        require(all(a.get('usable') for a in self.accounts), 'not all accounts have verified project access')
        require(len({a['subject'] for a in self.accounts}) == len(self.accounts), 'duplicate account subject')
        if self.report['credits']['applicable']:
            self.point = 'billing/baseline'
            self.before = stable_snapshot(self.portal, self.project, self.args, self.stop, self.report['credits'])
            require(decimal(self.before['account']['balance']) > 0, 'dedicated Credits account is not funded')
        self.point = 'create'
        self.cluster.check_capacity(self.args.stage)
        self.records.extend({'index': i, 'externalSessionId': f'{self.run_id}-{i:04d}', 'status': 'not_requested'}
                            for i in range(self.args.environments))
        print(f'Creating {len(self.records)} sandboxes...', flush=True)
        self.parallel('create', self.records, self.create)
        created = [r for r in self.records if r.get('accepted')]
        require(len({r['sandboxId'] for r in created}) == len(created), 'duplicate sandbox id in create responses')
        require(created, 'no accepted sandboxes')
        self.point = 'settle'
        self.measure(created)

    def cleanup_sandboxes(self):
        attempted = [r for r in self.records if 'tRequest' in r]
        if not attempted:
            return
        # A response may have been lost even when the server committed. Resolve
        # only exact issued session/issuer/subject tuples, never a name prefix.
        rows = {}
        try:
            rows = self.listing(attempted)
        except ERRORS as error:
            self.fail('cleanup/discovery', message(error))
        owned = [r for r in attempted if r.get('sandboxId')]
        self.cleanup['owned'] = len(owned)
        self.parallel('cleanup/delete', [r for r in owned if rows.get(r['sandboxId'], {}).get('status')
                                         not in ('deleted', 'deleting')], self.delete)
        deadline = time.monotonic() + self.args.cleanup_timeout
        remaining = owned
        use_listing = True
        while remaining:
            rows = {}
            if use_listing:
                try:
                    rows = self.listing(remaining)
                except ERRORS as error:
                    self.fail('cleanup/list', message(error))
                    use_listing = False
            waiting, retiring = [], []
            owners = {}
            for record in remaining:
                sid = record['sandboxId']
                try:
                    row = rows.get(sid)
                    if row is None:
                        row = self.portal.get('/api/v1/sandboxes/' + sid)
                        self.identify(record, row)
                    record['deleteStatus'] = row['status']
                    require(row['status'] in ('deleting', 'deleted'), 'sandbox not in deletion after DELETE')
                    if row.get('resourceId') is not None:
                        require(not record.get('resourceId') or row['resourceId'] == record['resourceId'],
                                'sandbox changed resource identity during cleanup')
                        record['resourceId'] = identifier(row['resourceId'])
                    if record.get('resourceId'):
                        owners[record['resourceId']] = sid
                    retiring.append(record)
                except ERRORS as error:
                    self.fail(f"cleanup/terminal/{record['index']}", message(error))
            states = pod_states(self.pods(), owners) if owners else {}
            for record in retiring:
                if record['deleteStatus'] != 'deleted' or record.get('resourceId') in states:
                    waiting.append(record)
                else:
                    record.setdefault('tDeleted', time.time())
                    self.cleanup['deleted'] += 1
            remaining = waiting
            if remaining:
                require(time.monotonic() < deadline, f'{len(remaining)} deletions unconfirmed at cleanup timeout')
                time.sleep(self.args.sample_interval)

    def remove_member(self, account):
        subject = urllib.parse.quote(account['subject'], safe='')
        path = self.project_path + '/members/' + subject + '?' + urllib.parse.urlencode({'issuer': self.portal.issuer})
        try:
            member = self.portal.get(path)
        except ApiError as error:
            if error.status == 404 and 'membership' not in account:
                return
            raise
        if 'membership' not in account:
            # Resolve a lost response via its original mutation receipt. A
            # pre-existing membership conflicts rather than being overwritten.
            self.add_member(account)
        require(member['id'] == account['membership'] and member['role'] == 'editor',
                'membership changed; refusing to delete it')
        result = self.portal.call('DELETE', path, key=f"{self.run_id}:remove-member:{account['index']}")
        require(result['deleted'] is True, 'membership removal not confirmed')
        account['removed'] = True

    def disable(self, account):
        username = account['user']['username']
        if 'receipt' not in account:
            # Search only to decide if a lost POST receipt needs recovery.
            # A username match alone is never authority to disable an account.
            path = '/api/v1/admin/accounts?' + urllib.parse.urlencode({'q': username})
            if not any(a['issuer'] == self.portal.issuer and a['username'] == username
                       and a['createdBy'] == self.admin_subject for a in items(self.portal, path)):
                return
            self.request_account(account)
        if 'id' not in account:
            row = account_operation(self.portal, account['receipt'], 'createAccount', username)
            account['id'] = identifier(row['accountId'])
        aid = account['id']
        path = '/api/v1/admin/accounts/' + aid
        detail = self.portal.call('GET', path)
        require(detail['id'] == aid and detail['issuer'] == self.portal.issuer and detail['username'] == username,
                'refusing to disable an unrecognized account')
        receipt = self.portal.call('POST', path + '/disable', key=f'{self.run_id}:disable:{aid}')
        account_operation(self.portal, receipt, 'disableAccount', username, aid)
        require(self.portal.call('GET', path)['status'] == 'disabled', 'account disable not confirmed')
        account['disabled'] = True

    def restore_quota(self):
        if self.quota:
            self.quota.restore()
            self.cleanup['limitsRestored'] = True

    def settle(self):
        if not self.before or not self.records or self.stop.is_set():
            return
        resources = {r['resourceId'] for r in self.records if r.get('resourceId')}
        require(resources and len(resources) == self.args.environments, 'missing run resource ids for Credits proof')
        credits = self.report['credits']
        after = stable_snapshot(self.portal, self.project, self.args, self.stop, credits, self.before, resources)
        require(self.portal.call('GET', '/api/v1/admin/billing-settings') == self.settings,
                'billing settings changed during the run')
        rates = {r['id']: r for r in items(self.portal, '/api/v1/admin/rates')}
        with localcontext() as context:
            context.prec = 90
            credits.update(verify_credits(self.before, after, resources, rates))

    def execute(self):
        try:
            self.workload()
        except ERRORS as error:
            self.fail(self.point, message(error))
        finally:
            # No rollback step may suppress or prevent a later independent one.
            for point, step in (('cleanup/sandboxes', self.cleanup_sandboxes),
                                ('cleanup/limits', self.restore_quota),
                                ('cleanup/membership', lambda: self.parallel('cleanup/membership',
                                 [a for a in self.accounts if a.get('memberRequested')], self.remove_member, 6)),
                                ('cleanup/accounts', lambda: self.parallel('cleanup/accounts',
                                 [a for a in self.accounts if a.get('accountRequested')], self.disable, 6)),
                                ('billing/settlement', self.settle)):
                try:
                    step()
                except ERRORS as error:
                    self.fail(point, message(error))
        self.report['accounts'] = {'usable': sum(bool(a.get('usable')) for a in self.accounts),
                                   'fromVerificationSecret': sum(a['existing'] for a in self.accounts),
                                   'created': sum('id' in a for a in self.accounts)}
        self.cleanup.update(accountsDisabled=sum(bool(a.get('disabled')) for a in self.accounts),
                            membershipsRemoved=sum(bool(a.get('removed')) for a in self.accounts))
        finalize(self.report)


def finalize(report):
    creation, sampling, release = report['creation'], report['sampling'], report['release']
    records = creation['records']
    succeeded = [r for r in records if 'tReady' in r and 'error' not in r]
    failed = sum('error' in r for r in records)
    creation.update(accepted=sum(bool(r.get('accepted')) for r in records), succeeded=len(succeeded),
                    failed=failed, incomplete=creation['requested'] - len(succeeded) - failed)
    sampling['readyLatency'] = distribution([r['latencySeconds'] for r in succeeded])
    for key in ('ready', 'running'):
        sampling['max' + key.capitalize()] = max((s[key] for s in sampling['samples']), default=0)
    pending = [r for r in records if 'reasonAtRelease' in r]
    drained = [r for r in pending if 'drainRunningSeconds' in r and 'drainReadySeconds' in r and not r.get('error')]
    donors = {sid for wave in release['waves'] for sid in wave['sandboxIds']}
    release.update(drained=len(drained), released=sum(r.get('sandboxId') in donors and r.get('releaseConfirmed', False)
                                                       for r in records),
                   drainLatency=distribution([r['drainRunningSeconds'] for r in drained]),
                   drainReadyLatency=distribution([r['drainReadySeconds'] for r in drained]))
    cleanup = report['cleanup']
    complete = (creation['accepted'] == len(succeeded) == creation['requested'] == cleanup['deleted']
                and all(r['status'] == 'ready' and r.get('deleteStatus') == 'deleted' and 'tDeleted' in r
                        for r in records)
                and release['waves'] and len(drained) == release['pendingAtRelease']
                and release['released'] == len(donors) and cleanup.get('limitsRestored')
                and report['accounts']['created'] == cleanup['accountsDisabled'] and not cleanup['failed']
                and report['credits']['verified'])
    if not complete and not report['failures']:
        report['failures'].append({'point': 'acceptance', 'message': 'incomplete capacity, cleanup or Credits evidence'})
    report['passed'] = not report['failures']
    report['finishedAt'] = time.time()


def render_summary(report):
    c, s, r, b, cleanup = (report[k] for k in ('creation', 'sampling', 'release', 'credits', 'cleanup'))
    lines = [f"# Capacity {report['runId']}: {'PASS' if report['passed'] else 'FAIL'}",
             f"- Project: {report.get('project', {}).get('id', 'n/a')}; 1 CPU / 2Gi per slot",
             f"- Requested {c['requested']}; accepted {c['accepted']}; Ready {c['succeeded']}; "
             f"failed {c['failed']}; incomplete {c['incomplete']}",
             f"- Peak Running {s['maxRunning']}, Ready {s['maxReady']}; creation-to-Ready (s): {s['readyLatency']}",
             f"- Released {r['released']} in {len(r['waves'])} waves; initial resource queue "
             f"{r.get('pendingAtRelease', 'not measured')}, drained {r['drained']}",
             f"- Release-to-Running (s): {r['drainLatency']}; release-to-Ready (s): {r['drainReadyLatency']}",
             f"- Credits: {'verified' if b['verified'] else 'NOT VERIFIED'}; "
             f"charged {b.get('chargeTotal', 'n/a')}, balance {b.get('balanceBefore', 'n/a')} → {b.get('balanceAfter', 'n/a')}",
             f"- Cleanup: {cleanup['deleted']} deleted, {cleanup['accountsDisabled']} accounts disabled, "
             f"{cleanup['membershipsRemoved']} memberships removed, limits restored: {cleanup.get('limitsRestored', 'n/a')}"]
    reasons = Counter()
    for sample in s['samples']:
        reasons.update(sample['pendingReasons'])
    lines.append(f'- Pending reasons across samples: {dict(reasons)}')
    lines.extend(f"- {f['point']}: {f['message']}" for f in report['failures'][:20])
    return '\n'.join(lines)


def parse_args():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument('--stage', choices=('dev', 'test'), default='test')
    parser.add_argument('--environments', type=int, default=100)
    parser.add_argument('--concurrency', type=int, default=20)
    parser.add_argument('--namespace-filter')
    parser.add_argument('--json', metavar='NEW_PATH')
    parser.add_argument('--kubeconfig')
    parser.add_argument('--bootstrap-vars')
    for option, default in (('sample-interval', 5), ('settle-timeout', 900), ('drain-timeout', 900),
                            ('stall-timeout', 180), ('cleanup-timeout', 600), ('billing-timeout', 300),
                            ('min-ready-seconds', 30)):
        parser.add_argument('--' + option, type=float, default=default, help=f'seconds (default: {default})')
    args = parser.parse_args()
    if not 1 <= args.environments <= 1000 or not 1 <= args.concurrency <= 100:
        parser.error('require 1..1000 environments and 1..100 concurrent requests')
    for name, value in vars(args).items():
        if name.endswith(('_timeout', '_interval', '_seconds')) and not (math.isfinite(value) and value > 0):
            parser.error('--' + name.replace('_', '-') + ' must be finite and positive')
    return args


def main():
    args = parse_args()
    report = {'runId': f'lw-{args.stage}-loadtest-{uuid.uuid4().hex[:16]}', 'stage': args.stage,
              'startedAt': time.time(), 'concurrency': args.concurrency, 'failures': [],
              'creation': {'requested': args.environments, 'records': []},
              'sampling': {'intervalSeconds': args.sample_interval, 'samples': []},
              'release': {'waves': []}, 'credits': {'verified': False}, 'cleanup': {'failed': 0, 'deleted': 0}}
    stop = threading.Event()
    interrupted = []
    def interrupt(signum, _frame):
        # Defer interruption until in-flight mutation receipts are recorded;
        # never interrupt compensating requests with a second signal.
        interrupted.append(signum)
        stop.set()
    for sig in (signal.SIGINT, signal.SIGTERM, signal.SIGHUP):
        signal.signal(sig, interrupt)
    output = None
    try:
        if args.json:
            output = open(args.json, 'x', encoding='utf-8', opener=lambda path, flags: os.open(path, flags, 0o600))
        Run(args, report, stop).execute()
        if interrupted:
            report['passed'] = False
            report['failures'].append({'point': 'signal', 'message': 'interrupted'})
        if output:
            json.dump(report, output, indent=2, allow_nan=False)
        print(render_summary(report))
        return 128 + interrupted[0] if interrupted else int(not report['passed'])
    except ERRORS as error:
        print('Capacity test failed: ' + message(error), file=sys.stderr)
        return 1
    finally:
        if output:
            output.close()


if __name__ == '__main__':
    sys.exit(main())
