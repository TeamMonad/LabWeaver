#!/usr/bin/env -S python3 -I
"""Provision dev/test verification inputs through real Supervisor APIs after deployment.

No principal, project UUID, consumer record, client secret or cluster is invented.
Only the operator transport reads the succeeded worker's protected credential file;
the suite Job itself never receives Kubernetes administrator credentials.
"""
import argparse
import base64
import json
import os
from pathlib import Path
import ssl
import subprocess
import time
import urllib.parse
import urllib.request
import yaml

ROOT = Path(__file__).resolve().parents[1]
parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('--stage', choices=('dev', 'test'), required=True)
parser.add_argument('--seed-profile', action='store_true')
args = parser.parse_args()
stage = args.stage
ns = 'lw-' + stage
base = 'https://' + stage + '.labweaver.2018wzh.top'
config_path = Path(os.environ['LABWEAVER_BOOTSTRAP_VARS'])
if not config_path.is_absolute() or config_path.is_symlink() or config_path.stat().st_mode & 0o077:
    raise ValueError('protected bootstrap config is required')
config = yaml.safe_load(config_path.read_text())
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
issuer = 'https://keycloak.labweaver.2018wzh.top/realms/' + ns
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
profile_revision = None
if args.seed_profile:
    manifest = json.loads((ROOT / '.tmp/cluster' / stage / 'digests.json').read_text())
    profile = api('/api/v1/sandbox-profiles/python-data')
    revision = profile['revision']
    profile['imageDigest'] = manifest['images']['python-data']
    profile['enabled'] = True
    profile = api('/api/v1/sandbox-profiles/python-data', 'PATCH', profile, 'python-data-profile-' + str(revision), revision)
    profile_revision = profile['revision']
project = api('/api/v1/projects', 'POST', {'name': ns + '-verification-billing', 'description': 'Dedicated verification inputs'}, 'billing-project')
project_id = project['id']
consumers = []
for index in (1, 2):
    client_id = ns + '-verification-consumer-' + str(index)
    accepted = api('/api/v1/admin/clients', 'POST', {'clientId': client_id, 'allowedTenants': [client_id, 'tenant-a', 'tenant-b'], 'allowedProfiles': ['python-data'], 'maxActiveSandboxes': 2, 'defaultClusterId': cluster_id, 'billingProjectId': project_id, 'canDelegateSubject': True, 'enabled': True}, 'consumer-' + str(index))
    status_url = accepted['statusUrl']
    if not status_url.startswith('/api/v1/projects/operations/'):
        raise ValueError('unexpected client operation owner')
    deadline = time.monotonic() + 180
    while True:
        operation = api(status_url)
        if operation['status'] == 'succeeded':
            break
        if operation['status'] in ('failed', 'cancelled'):
            raise RuntimeError('Supervisor client provisioning failed')
        if time.monotonic() >= deadline:
            raise TimeoutError('Supervisor client provisioning deadline exceeded')
        time.sleep(2)
    result = operation['result']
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
    consumers.append({'consumerId': result['consumerId'], **credentials})
if args.seed_profile:
    credential_path = Path(config['privateDir']) / ('cli-consumer-' + stage + '.json')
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
print(json.dumps({'stage': stage, 'clusterId': cluster_id, 'billingProjectId': project_id, 'consumerIds': [c['consumerId'] for c in consumers], 'profileRevision': profile_revision}))
