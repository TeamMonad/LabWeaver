#!/usr/bin/env python3
"""Bounded authenticated prod canary for one pre-authorized consumer; no fault injection.

Steps, in order, each deleting what it created in its own finally:
  sandbox  - execute, publish and download an artifact (profile from auth.json, default ubuntu-24.04)
  docker   - rootless `docker run --rm hello-world` in an ubuntu-24.04-docker sandbox
  task     - one CPU task on the builtin ubuntu-24.04 image; terminal phase and log marker
  vm       - VM create (halted), start, stop, delete from auth.json `vmImageId`
The first failing step stops the run; later steps are reported as not run."""
import hashlib
import json
import os
from pathlib import Path
import ssl
import sys
import time
import urllib.error
import urllib.parse
import urllib.request
import uuid

if os.environ.get('LABWEAVER_SMOKE_ONLY') != '1':
    raise SystemExit('smoke requires its dedicated restricted Job identity')
# Set by `cargo xtask cluster smoke` below the Job's activeDeadlineSeconds so finally-cleanup
# still runs before Kubernetes kills the Pod; never defaulted here.
try:
    BUDGET = int(os.environ['LABWEAVER_SMOKE_BUDGET_SECONDS'])
except (KeyError, ValueError):
    raise SystemExit('LABWEAVER_SMOKE_BUDGET_SECONDS must be set to an integer number of seconds (cargo xtask cluster smoke sets it)') from None
# Seconds kept back from the work steps for the deletes in their finally blocks.
CLEANUP_RESERVE = 600
if BUDGET <= CLEANUP_RESERVE + 300:
    raise SystemExit('LABWEAVER_SMOKE_BUDGET_SECONDS=%d leaves no work time after the %d s cleanup reserve' % (BUDGET, CLEANUP_RESERVE))
started = time.monotonic()
hard_deadline = started + BUDGET
work_deadline = hard_deadline - CLEANUP_RESERVE

auth = json.loads(Path(os.environ['LABWEAVER_VERIFICATION_AUTH_FILE']).read_text())
if auth.get('smokeOnly') is not True:
    raise SystemExit('smoke requires a smoke-only client record')
consumer = str(uuid.UUID(auth['consumerId']))
# Validated before anything is created: a smoke without VM coverage is a failed smoke, not a skip.
if not auth.get('vmImageId'):
    raise SystemExit('smoke VM step needs auth.json vmImageId: the UUID of a ready vm_disk catalog image visible to the smoke project')
vm_image = str(uuid.UUID(auth['vmImageId']))
base = os.environ['LABWEAVER_BASE_URL'].rstrip('/')
context = ssl.create_default_context(cafile=auth.get('caFile'))


class SafeRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        if urllib.parse.urlsplit(newurl).scheme != 'https':
            raise ValueError('canary refuses an unencrypted download redirect')
        redirected = super().redirect_request(req, fp, code, msg, headers, newurl)
        if redirected and urllib.parse.urlsplit(req.full_url).netloc != urllib.parse.urlsplit(newurl).netloc:
            redirected.remove_header('Authorization')
        return redirected


opener = urllib.request.build_opener(urllib.request.HTTPSHandler(context=context), SafeRedirect())


def request(url, method='GET', body=None, headers=None):
    req = urllib.request.Request(url, data=body, method=method, headers=headers or {})
    try:
        with opener.open(req, timeout=30) as response:
            return response.status, response.read(1024 * 1024)
    except urllib.error.HTTPError as error:
        # Only the problem's code/detail; never echo token responses or request headers.
        problem = {}
        if url.startswith(base + '/api/'):
            try:
                problem = json.loads(error.read(65536))
            except ValueError:
                pass
        raise RuntimeError('HTTP %d %s %s diagnosticCode=%s detail=%s' % (
            error.code, method, urllib.parse.urlsplit(url).path, problem.get('diagnosticCode'), problem.get('detail'))) from None


_, discovery = request(auth['issuer'].rstrip('/') + '/.well-known/openid-configuration')
endpoint = json.loads(discovery)['token_endpoint']
if not endpoint.startswith('https://'):
    raise SystemExit('OIDC token endpoint must use TLS')
token = {'value': None, 'refreshAt': 0.0}


def bearer():
    # The run outlives one access token; refresh at 60% of its lifetime.
    if token['value'] is None or time.monotonic() >= token['refreshAt']:
        _, raw = request(endpoint, 'POST', urllib.parse.urlencode({'grant_type': 'client_credentials', 'client_id': auth['clientId'], 'client_secret': auth['clientSecret']}).encode(), {'Content-Type': 'application/x-www-form-urlencoded'})
        grant = json.loads(raw)
        token['value'] = grant['access_token']
        token['refreshAt'] = time.monotonic() + 0.6 * int(grant.get('expires_in', 60))
    return {'Authorization': 'Bearer ' + token['value']}


def api(path, method='GET', value=None):
    if not path.startswith('/api/v1/'):
        raise ValueError('invalid canary API path')
    h = {**bearer(), 'Content-Type': 'application/json'}
    if method != 'GET':
        h['Idempotency-Key'] = 'smoke:' + str(uuid.uuid4())
    _, data = request(base + path, method, None if value is None else json.dumps(value).encode(), h)
    return json.loads(data) if data else None


def api_text(path):
    _, data = request(base + path, headers=bearer())
    return data.decode('utf-8', 'replace')


def poll(read, field, done, failed, seconds, cleanup=False):
    """Bounded by the step timeout and by the work deadline (cleanup: the hard budget deadline)."""
    until = min(time.monotonic() + seconds, hard_deadline if cleanup else work_deadline)
    while True:
        result = read()
        state = result.get(field)
        if state in done:
            return result
        if state in failed:
            raise RuntimeError('canary ' + field + '=' + str(state) + ' diagnosticCode=' + str(result.get('diagnosticCode')))
        if time.monotonic() >= until:
            raise TimeoutError('canary deadline exceeded waiting for %s in %s (last %s)' % (field, sorted(done), state))
        time.sleep(2)


scope = {'project': None, 'cluster': None}


def check_sandbox_scope(value):
    if str(uuid.UUID(value['consumerId'])) != consumer or str(uuid.UUID(value['projectId'])) != scope['project']:
        raise RuntimeError('canary consumer/project scope mismatch')
    return value


def check_resource_scope(value):
    if str(uuid.UUID(value['projectId'])) != scope['project'] or value['owner']['ownerService'] != 'project':
        raise RuntimeError('canary resource project/owner scope mismatch')
    return value


def with_sandbox(profile, lifetime, work):
    """Create one sandbox, wait ready, run work(path), always delete and read back deleted."""
    body = {'externalSessionId': 'verification:' + str(uuid.uuid4()), 'profile': profile, 'idleTimeoutSeconds': 300, 'maxLifetimeSeconds': lifetime}
    if auth.get('clusterId'):
        body['clusterId'] = auth['clusterId']
    sandbox = api('/api/v1/sandboxes', 'POST', body)
    sid = str(uuid.UUID(sandbox['sandboxId']))
    if scope['project'] is None:
        scope['project'] = str(uuid.UUID(sandbox['projectId']))
        scope['cluster'] = str(uuid.UUID(sandbox['clusterId']))
    path = '/api/v1/sandboxes/' + sid
    check_sandbox_scope(sandbox)
    try:
        poll(lambda: check_sandbox_scope(api(path)), 'status', {'ready'}, {'failed'}, 600)
        return {'sandboxId': sid, **work(path)}
    finally:
        # Scope is rechecked before every mutation; a deleted state is only reported after
        # Resource confirms compute and dedicated PVC removal.
        check_sandbox_scope(api(path))
        api(path, 'DELETE')
        poll(lambda: check_sandbox_scope(api(path)), 'status', {'deleted'}, {'failed'}, 600, cleanup=True)


def execute(path, argv, timeout):
    execution = api(path + '/executions', 'POST', {'argv': argv, 'cwd': '/workspace', 'timeoutSeconds': timeout})
    eid = str(uuid.UUID(execution['executionId']))
    result = poll(lambda: api(path + '/executions/' + eid), 'state', {'succeeded'}, {'failed', 'cancelled', 'timed_out', 'interrupted'}, timeout + 60)
    return eid, result


def sandbox_step(path):
    marker = 'labweaver-verification-' + str(uuid.uuid4()) + '\n'
    eid, _ = execute(path, ['python3', '-c', 'from pathlib import Path; Path("/workspace/verification.txt").write_text(' + repr(marker) + ')'], 30)
    artifact = api(path + '/artifacts', 'POST', {'paths': ['verification.txt'], 'retentionSeconds': 600})
    if isinstance(artifact, dict) and 'items' in artifact:
        artifact = artifact['items']
    item = artifact[0] if isinstance(artifact, list) else artifact
    aid = str(uuid.UUID(item['artifactId']))
    _, content = request(base + '/api/v1/artifacts/' + aid + '/download', headers=bearer())
    if content != marker.encode() or hashlib.sha256(content).hexdigest() != item['sha256'].removeprefix('sha256:'):
        raise RuntimeError('canary artifact byte/hash mismatch')
    return {'executionId': eid, 'artifactId': aid, 'sha256': hashlib.sha256(content).hexdigest()}


def docker_step(path):
    # lw-runtime supervises the rootless dockerd and exports DOCKER_HOST; wait until it answers.
    script = 'for i in $(seq 60); do docker info >/dev/null 2>&1 && break; sleep 2; done; docker run --rm hello-world'
    eid, result = execute(path, ['bash', '-c', script], 600)
    if 'Hello from Docker!' not in result['stdout']['text']:
        raise RuntimeError('docker run hello-world output lacks "Hello from Docker!"')
    return {'executionId': eid, 'helloFromDocker': True}


def cluster_id():
    if auth.get('clusterId'):
        return str(uuid.UUID(auth['clusterId']))
    return scope['cluster']


def create_resource(kind, spec, created):
    """POST a project-owned resource; register it for cleanup as soon as Resource names it."""
    project = scope['project']
    accepted = api('/api/v1/resources', 'POST', {'projectId': project, 'clusterId': cluster_id(), 'owner': {'projectId': project, 'ownerService': 'project', 'ownerId': project}, 'kind': kind, 'spec': spec})
    status_path = accepted['statusUrl']
    operation = api(status_path)
    if operation.get('resourceId'):
        created.append(str(uuid.UUID(operation['resourceId'])))
    operation = poll(lambda: api(status_path), 'status', {'succeeded'}, {'failed', 'cancelled'}, 900)
    rid = str(uuid.UUID(operation['resourceId']))
    if rid not in created:
        created.append(rid)
    return rid, operation['operationId']


def operate(rid, action):
    accepted = api('/api/v1/resources/' + rid + '/' + action, 'POST')
    poll(lambda: api(accepted['statusUrl']), 'status', {'succeeded'}, {'failed', 'cancelled'}, 900)
    return accepted['operationId']


def delete_resources(created):
    failures = []
    for rid in reversed(created):
        try:
            path = '/api/v1/resources/' + rid
            if check_resource_scope(api(path))['status'] != 'deleted':
                accepted = api(path, 'DELETE')
                poll(lambda: api(accepted['statusUrl']), 'status', {'succeeded'}, {'failed', 'cancelled'}, 900, cleanup=True)
            poll(lambda: check_resource_scope(api(path)), 'status', {'deleted'}, {'failed'}, 300, cleanup=True)
        except Exception as error:
            failures.append(rid + ': ' + str(error))
    if failures:
        raise RuntimeError('resource cleanup failed: ' + '; '.join(failures))


def builtin_image(project):
    images = api('/api/v1/images?' + urllib.parse.urlencode({'kind': 'container', 'projectId': project}))['items']
    matches = [image for image in images if ((image.get('source') or {}).get('builtin') or {}).get('name') == 'ubuntu-24.04' and image['status'] == 'ready']
    if len(matches) != 1:
        raise RuntimeError('expected one ready builtin ubuntu-24.04 container image, saw %d' % len(matches))
    return matches[0]['imageId']


def task_step():
    created = []
    try:
        image = builtin_image(scope['project'])
        marker = 'labweaver-task-' + str(uuid.uuid4())
        rid, operation = create_resource('task', {'imageId': image, 'argv': ['sh', '-c', 'echo ' + marker], 'env': {}, 'cpu': '1', 'memory': '1Gi', 'timeoutSeconds': 300, 'egressPolicy': 'offline', 'class': 'batch'}, created)
        def task_phase():
            # The exact task phase is observation.phase; public status maps succeeded to stopped.
            resource = check_resource_scope(api('/api/v1/resources/' + rid))
            return {'phase': (resource.get('observation') or {}).get('phase')}
        done = poll(task_phase, 'phase', {'succeeded'}, {'failed', 'cancelled'}, 900)
        if marker not in api_text('/api/v1/resources/' + rid + '/logs?tailLines=50'):
            raise RuntimeError('task log lacks its marker')
        return {'resourceId': rid, 'createOperation': operation, 'phase': done['phase'], 'logMarker': True}
    finally:
        delete_resources(created)


def vm_step():
    created = []
    try:
        image = api('/api/v1/images?' + urllib.parse.urlencode({'kind': 'vm_disk', 'projectId': scope['project']}))['items']
        if not any(item['imageId'] == vm_image and item['status'] == 'ready' for item in image):
            raise RuntimeError('auth.json vmImageId is not a ready vm_disk image visible to the smoke project')
        rid, operation = create_resource('vm', {'imageId': vm_image, 'cpu': 1, 'memory': '2Gi', 'systemDiskGiB': 20, 'firmware': 'bios', 'interfaces': [], 'sshAuthorizedKeys': [], 'egressPolicy': 'offline', 'start': False}, created)
        path = '/api/v1/resources/' + rid
        # Halted VM: the system disk clone finishes before Resource reports stopped.
        poll(lambda: check_resource_scope(api(path)), 'status', {'stopped'}, {'failed'}, 900)
        start = operate(rid, 'start')
        ready = poll(lambda: check_resource_scope(api(path)), 'status', {'ready'}, {'failed'}, 900)
        stop = operate(rid, 'stop')
        poll(lambda: check_resource_scope(api(path)), 'status', {'stopped'}, {'failed'}, 600)
        return {'resourceId': rid, 'createOperation': operation, 'startOperation': start, 'stopOperation': stop, 'nodeName': (ready.get('observation') or {}).get('nodeName')}
    finally:
        delete_resources(created)


evidence = {'consumerId': consumer, 'budgetSeconds': BUDGET}
steps = [
    ('sandbox', lambda: with_sandbox(auth.get('profile', 'ubuntu-24.04'), 600, sandbox_step)),
    ('docker', lambda: with_sandbox('ubuntu-24.04-docker', 1200, docker_step)),
    ('task', task_step),
    ('vm', vm_step),
]
failed = None
for name, step in steps:
    if failed:
        evidence[name] = {'passed': False, 'notRun': 'stopped after ' + failed + ' failed'}
        continue
    try:
        if time.monotonic() >= work_deadline:
            raise TimeoutError('smoke budget exhausted before this step')
        evidence[name] = {'passed': True, **step()}
    except Exception as error:
        failed = name
        evidence[name] = {'passed': False, 'failure': str(error) or type(error).__name__}
evidence['projectId'] = scope['project']
evidence['elapsedSeconds'] = round(time.monotonic() - started)
evidence['passed'] = failed is None
print(json.dumps(evidence))
if failed:
    sys.exit('smoke failed at step ' + failed)
