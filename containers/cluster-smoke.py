#!/usr/bin/env python3
"""Bounded authenticated canary for one pre-authorized consumer; no fault injection."""
import hashlib
import json
import os
from pathlib import Path
import ssl
import time
import urllib.error
import urllib.parse
import urllib.request
import uuid

if os.environ.get('LABWEAVER_SMOKE_ONLY') != '1':
    raise SystemExit('smoke requires its dedicated restricted Job identity')
auth = json.loads(Path(os.environ['LABWEAVER_VERIFICATION_AUTH_FILE']).read_text())
if auth.get('smokeOnly') is not True:
    raise SystemExit('smoke requires a smoke-only client record')
consumer = str(uuid.UUID(auth['consumerId']))
base = os.environ['LABWEAVER_BASE_URL'].rstrip('/')
context = ssl.create_default_context(cafile=auth.get('caFile'))

class SafeRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, response_headers, newurl):
        if urllib.parse.urlsplit(newurl).scheme != 'https':
            raise ValueError('canary refuses an unencrypted download redirect')
        redirected = super().redirect_request(req, fp, code, msg, response_headers, newurl)
        if redirected and urllib.parse.urlsplit(req.full_url).netloc != urllib.parse.urlsplit(newurl).netloc:
            redirected.remove_header('Authorization')
        return redirected

opener = urllib.request.build_opener(urllib.request.HTTPSHandler(context=context), SafeRedirect())

def request(url, method='GET', body=None, headers=None):
    req = urllib.request.Request(url, data=body, method=method, headers=headers or {})
    with opener.open(req, timeout=30) as response:
        data = response.read(1024 * 1024)
        return response.status, data

_, discovery = request(auth['issuer'].rstrip('/') + '/.well-known/openid-configuration')
endpoint = json.loads(discovery)['token_endpoint']
if not endpoint.startswith('https://'):
    raise SystemExit('OIDC token endpoint must use TLS')
_, token = request(endpoint, 'POST', urllib.parse.urlencode({'grant_type': 'client_credentials', 'client_id': auth['clientId'], 'client_secret': auth['clientSecret']}).encode(), {'Content-Type': 'application/x-www-form-urlencoded'})
headers = {'Authorization': 'Bearer ' + json.loads(token)['access_token']}

def api(path, method='GET', value=None):
    if not path.startswith('/api/v1/'):
        raise ValueError('invalid canary API path')
    h = {**headers, 'Content-Type': 'application/json'}
    if method != 'GET':
        h['Idempotency-Key'] = 'smoke:' + str(uuid.uuid4())
    _, data = request(base + path, method, None if value is None else json.dumps(value).encode(), h)
    return json.loads(data) if data else None

def check_sandbox_scope(value):
    if str(uuid.UUID(value['consumerId'])) != consumer or str(uuid.UUID(value['projectId'])) != project:
        raise RuntimeError('canary consumer/project scope mismatch')

def poll(path, field, done, failed, seconds=180):
    until = time.monotonic() + seconds
    while time.monotonic() < until:
        result = api(path)
        if path == '/api/v1/sandboxes/' + sid:
            check_sandbox_scope(result)
        state = result.get(field)
        if state in done:
            return result
        if state in failed:
            raise RuntimeError('canary ' + field + '=' + str(state) + ' diagnosticCode=' + str(result.get('diagnosticCode')))
        time.sleep(2)
    raise TimeoutError('canary deadline exceeded')

body = {'externalSessionId': 'verification:' + str(uuid.uuid4()), 'profile': auth.get('profile', 'ubuntu-24.04'), 'idleTimeoutSeconds': 300, 'maxLifetimeSeconds': 600}
if auth.get('clusterId'):
    body['clusterId'] = auth['clusterId']
sandbox = api('/api/v1/sandboxes', 'POST', body)
sid = str(uuid.UUID(sandbox['sandboxId']))
path = '/api/v1/sandboxes/' + sid
project = str(uuid.UUID(sandbox['projectId']))
check_sandbox_scope(sandbox)
try:
    ready = poll(path, 'status', {'ready'}, {'failed'})
    marker = 'labweaver-verification-' + str(uuid.uuid4()) + '\n'
    execution = api(path + '/executions', 'POST', {'argv': ['python3', '-c', 'from pathlib import Path; Path("/workspace/verification.txt").write_text(' + repr(marker) + ')'], 'cwd': '/workspace', 'timeoutSeconds': 30})
    eid = str(uuid.UUID(execution['executionId']))
    result = poll(path + '/executions/' + eid, 'state', {'succeeded'}, {'failed', 'cancelled', 'timed_out', 'interrupted'})
    check_sandbox_scope(api(path))
    artifact = api(path + '/artifacts', 'POST', {'paths': ['verification.txt'], 'retentionSeconds': 600})
    if isinstance(artifact, dict) and 'items' in artifact:
        artifact = artifact['items']
    item = artifact[0] if isinstance(artifact, list) else artifact
    aid = str(uuid.UUID(item['artifactId']))
    _, content = request(base + '/api/v1/artifacts/' + aid + '/download', headers=headers)
    if content != marker.encode() or hashlib.sha256(content).hexdigest() != item['sha256'].removeprefix('sha256:'):
        raise RuntimeError('canary artifact byte/hash mismatch')
    check_sandbox_scope(api(path))
    print(json.dumps({'consumerId': consumer, 'projectId': project, 'sandboxId': sid, 'executionId': eid, 'artifactId': aid, 'sha256': hashlib.sha256(content).hexdigest()}))
finally:
    check_sandbox_scope(api(path))
    api(path, 'DELETE')
    poll(path, 'status', {'deleted'}, {'failed'})
# A deleted state is only reported after Resource confirms compute and dedicated PVC removal.
