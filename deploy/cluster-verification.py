#!/usr/bin/env -S python3 -I
"""Provision dev/test verification inputs through real Supervisor APIs after deployment.

No principal, project UUID, consumer record, client secret or cluster is invented.
Only the operator transport reads the succeeded worker's protected credential file;
the suite Job itself never receives Kubernetes administrator credentials.
"""
import argparse
import base64
import hashlib
import json
import os
from pathlib import Path
import ssl
import subprocess
import sys
import time
import urllib.parse
import urllib.request
import yaml

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / 'deploy'))
from cluster_site import Site

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('--stage', choices=('dev', 'test'), required=True)
parser.add_argument('--seed-profile', action='store_true')
args = parser.parse_args()
stage = args.stage
ns = 'lw-' + stage
config_path = Path(os.environ['LABWEAVER_BOOTSTRAP_VARS'])
if not config_path.is_absolute() or config_path.is_symlink() or config_path.stat().st_mode & 0o077:
    raise ValueError('protected bootstrap config is required')
config = yaml.safe_load(config_path.read_text())
site = Site(config)
base = site.portal_url(stage)
kubeconfig = Path(os.environ['KUBECONFIG'])
if not kubeconfig.is_absolute() or not kubeconfig.is_file():
    raise ValueError('explicit KUBECONFIG is required')

def kube(*argv, data=None):
    result = subprocess.run(['kubectl', '--kubeconfig', str(kubeconfig), '-n', ns, *argv], input=data, stdout=subprocess.PIPE, stderr=subprocess.PIPE, check=False)
    if result.returncode:
        raise RuntimeError('verification credential transport failed')
    return result.stdout

secret = json.loads(kube('get', 'secret', 'lw-verification-auth', '-o', 'json'))
auth = json.loads(base64.b64decode(secret['data']['auth.json']))
issuer = site.issuer(stage)
if auth['issuer'] != issuer:
    raise ValueError('verification issuer mismatch')
context = ssl.create_default_context(cafile=auth.get('caFile'))
token = None
token_until = 0

def http(url, method='GET', body=None, headers=None, form=False):
    data = None if body is None else (urllib.parse.urlencode(body) if form else json.dumps(body)).encode()
    headers = {**(headers or {}), 'Content-Type': 'application/x-www-form-urlencoded' if form else 'application/json'}
    request = urllib.request.Request(url, data=data, headers=headers, method=method)
    with urllib.request.urlopen(request, context=context, timeout=30) as response:
        result = response.read(1024 * 1024)
        return json.loads(result) if result else None

discovery = http(issuer + '/.well-known/openid-configuration')
if discovery['issuer'] != issuer or not discovery['token_endpoint'].startswith(issuer + '/'):
    raise ValueError('OIDC discovery escaped the configured verification realm')

def api(path, method='GET', body=None, key=None, revision=None):
    global token, token_until
    if not path.startswith('/api/v1/'):
        raise ValueError('unexpected API result path')
    if time.monotonic() >= token_until:
        client = auth['passwordClient']
        credentials = http(discovery['token_endpoint'], 'POST', {'grant_type': 'password', 'client_id': client['clientId'], 'client_secret': client['clientSecret'], 'username': auth['admin']['username'], 'password': auth['admin']['password']}, form=True)
        token = credentials['access_token']
        token_until = time.monotonic() + max(1, credentials['expires_in'] - 30)
    headers = {'Authorization': 'Bearer ' + token}
    if key:
        headers['Idempotency-Key'] = 'v3:' + stage + ':verification:' + key
    if revision is not None:
        headers['If-Match'] = str(revision)
    return http(base + path, method, body, headers)

clusters = api('/api/v1/clusters?limit=200')['items']
selected = config.get('verificationClusterId')
if selected:
    clusters = [c for c in clusters if c['id'] == selected]
if len(clusters) != 1:
    raise ValueError('verification needs exactly one registered real cluster, or verificationClusterId selecting an actual returned cluster')
cluster_id = clusters[0]['id']
project = api('/api/v1/projects', 'POST', {'name': ns + '-verification-billing', 'description': 'Dedicated verification inputs'}, 'billing-project')
project_id = project['id']

def wait_operation(status_url):
    if not status_url.startswith('/api/v1/projects/operations/'):
        raise ValueError('unexpected client operation owner')
    deadline = time.monotonic() + 180
    while True:
        operation = api(status_url)
        if operation['status'] == 'succeeded':
            return operation['result']
        if operation['status'] in ('failed', 'cancelled'):
            raise RuntimeError('Supervisor client operation failed')
        if time.monotonic() >= deadline:
            raise TimeoutError('Supervisor client operation deadline exceeded')
        time.sleep(2)

def body_key(prefix, body):
    # The key names the exact request: a changed body is a new request, never a 409 replay.
    return prefix + '-' + hashlib.sha256(json.dumps(body, sort_keys=True).encode()).hexdigest()[:24]

def clients_by_id():
    found, cursor = {}, None
    while True:
        page = api('/api/v1/admin/clients?limit=200' + ('&cursor=' + urllib.parse.quote(cursor) if cursor else ''))
        found.update({c['clientId']: c for c in page['items']})
        cursor = page.get('nextCursor')
        if not cursor:
            return found

def read_credentials(result, client_id):
    path = Path(result['credentialFile'])
    if not path.is_absolute() or '..' in path.parts or not path.is_relative_to('/var/lib/labweaver/supervisor-credentials'):
        raise ValueError('Supervisor credential result escaped its designated private mount')
    pods = json.loads(kube('get', 'pods', '-l', 'app=supervisor-service', '-o', 'json'))['items']
    ready = [p for p in pods if any(c['type'] == 'Ready' and c['status'] == 'True' for c in p.get('status', {}).get('conditions', []))]
    if not ready:
        raise ValueError('no Ready Supervisor Pod can read the succeeded private receipt')
    credentials = json.loads(kube('exec', ready[0]['metadata']['name'], '--', '/usr/local/bin/lw-read-client-credential', str(path)))
    if set(credentials) != {'clientId', 'clientSecret'} or credentials['clientId'] != client_id:
        raise ValueError('Supervisor credential receipt does not match its operation')
    return credentials

# Converge the two consumers: create when absent, PATCH settings at the current revision when
# they differ, and rotate only when the stored secret has no credentials for that consumer.
existing = clients_by_id()
stored = {c['clientId']: c for c in auth.get('consumers', []) if c.get('clientSecret')}
consumers = []
for index in (1, 2):
    client_id = ns + '-verification-consumer-' + str(index)
    settings = {'allowedTenants': [client_id, 'tenant-a', 'tenant-b'], 'allowedProfiles': ['ubuntu-24.04'], 'maxActiveSandboxes': 2, 'defaultClusterId': cluster_id, 'billingProjectId': project_id, 'canDelegateSubject': True, 'enabled': True}
    current = existing.get(client_id)
    if current is None:
        body = {'clientId': client_id, **settings}
        result = wait_operation(api('/api/v1/admin/clients', 'POST', body, body_key('consumer-create', body))['statusUrl'])
        consumers.append({'consumerId': result['consumerId'], **read_credentials(result, client_id)})
        continue
    consumer_id = current['consumerId']
    if any(current.get(field) != value for field, value in settings.items()):
        key = body_key('consumer-update-' + consumer_id + '-r' + str(current['revision']), settings)
        wait_operation(api('/api/v1/admin/clients/' + consumer_id, 'PATCH', settings, key, current['revision'])['statusUrl'])
    previous = stored.get(client_id)
    if previous and previous.get('consumerId') == consumer_id:
        consumers.append(previous)
        continue
    # A rotation is always a new request; its key must not replay an earlier rotation.
    result = wait_operation(api('/api/v1/admin/clients/' + consumer_id + '/rotate', 'POST', None, 'consumer-rotate-' + consumer_id + '-' + os.urandom(12).hex())['statusUrl'])
    consumers.append({'consumerId': consumer_id, **read_credentials(result, client_id)})
# A rotation above invalidates an earlier CLI credential file, so an existing file is
# always rewritten with the current consumer-1 secret; --seed-profile creates it.
credential_path = Path(config['privateDir']) / ('cli-consumer-' + stage + '.json')
if args.seed_profile or credential_path.exists():
    if credential_path.parent.is_symlink() or credential_path.parent.stat().st_mode & 0o077:
        raise ValueError('CLI credential parent must remain protected')
    descriptor = os.open(credential_path, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
    with os.fdopen(descriptor, 'w') as stream:
        json.dump({'issuer': issuer, 'clientId': consumers[0]['clientId'], 'clientSecret': consumers[0]['clientSecret']}, stream)
    os.chmod(credential_path, 0o600)
auth.update({'consumers': consumers, 'billingProjectId': project_id, 'defaultClusterId': cluster_id})
secret['data']['auth.json'] = base64.b64encode(json.dumps(auth).encode()).decode()
secret['metadata'].pop('managedFields', None)
kube('replace', '-f', '-', data=json.dumps(secret).encode())
print(json.dumps({'stage': stage, 'clusterId': cluster_id, 'billingProjectId': project_id, 'consumerIds': [c['consumerId'] for c in consumers]}))
