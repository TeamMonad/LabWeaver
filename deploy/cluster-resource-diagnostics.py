#!/usr/bin/env -S python3 -I
"""Capture a stalled real resource before CLI cleanup; never retry or mutate it."""
import argparse
import json
import os
from pathlib import Path
import ssl
import subprocess
import urllib.error
import urllib.parse
import urllib.request
import sys
import uuid

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('--resource', type=uuid.UUID, required=True)
parser.add_argument('--project', type=uuid.UUID, required=True)
parser.add_argument('--since', required=True)
parser.add_argument('--output-dir', type=Path, required=True)
args = parser.parse_args()
sys.path.insert(0, str(Path(__file__).resolve().parent))
from cluster_site import load_file

if os.environ.get('LABWEAVER_BASE_URL') != load_file(os.environ['LABWEAVER_BOOTSTRAP_VARS']).portal_url('dev'):
    raise SystemExit('this diagnostic is restricted to authorized lw-dev resources')
if not args.output_dir.is_absolute() or args.output_dir.is_symlink() or args.output_dir.stat().st_mode & 0o077:
    raise SystemExit('protected existing output directory required')
ns = 'lw-dev'
resource = str(args.resource)
project = str(args.project)
base = os.environ['LABWEAVER_BASE_URL']
credentials = json.loads(Path(os.environ['LABWEAVER_CREDENTIALS_FILE']).read_text())
opener = urllib.request.build_opener(urllib.request.ProxyHandler({}), urllib.request.HTTPSHandler(context=ssl.create_default_context()))
request = urllib.request.Request(credentials['issuer'] + '/protocol/openid-connect/token', data=urllib.parse.urlencode({'grant_type': 'client_credentials', 'client_id': credentials['clientId'], 'client_secret': credentials['clientSecret']}).encode(), headers={'Content-Type': 'application/x-www-form-urlencoded'})
with opener.open(request, timeout=30) as response:
    token = json.load(response)['access_token']

def api(path):
    request = urllib.request.Request(base + path, headers={'Authorization': 'Bearer ' + token})
    try:
        response = opener.open(request, timeout=30)
    except urllib.error.HTTPError as response:
        with response:
            return {'httpStatus': response.code, 'body': json.load(response)}
    with response:
        return {'httpStatus': response.status, 'body': json.load(response)}

def kube(*words):
    return subprocess.check_output(['kubectl', '--kubeconfig', os.environ['KUBECONFIG'], *words], stderr=subprocess.DEVNULL)

def save(name, value):
    path = args.output_dir / name
    data = value if isinstance(value, bytes) else json.dumps(value, indent=2).encode()
    descriptor = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
    with os.fdopen(descriptor, 'wb') as output:
        output.write(data)
    return str(path)

result = {'resourceId': resource, 'projectId': project, 'resource': api('/api/v1/resources/' + resource)}
cluster = json.loads(kube('-n', ns, 'get', 'cluster', 'business-db', '-o', 'json'))
primary = cluster['status']['currentPrimary']
statement = "SELECT operation_id FROM resource.operations WHERE object_id='" + resource + "'::uuid ORDER BY created_at;"
operations = kube('-n', ns, 'exec', primary, '--', 'psql', '--no-psqlrc', '--set=ON_ERROR_STOP=1', '--tuples-only', '--no-align', '-d', 'labweaver', '-c', statement).decode().split()
result['operations'] = {str(uuid.UUID(value)): api('/api/v1/resources/operations/' + str(uuid.UUID(value))) for value in operations}
result['leases'] = json.loads(kube('-n', ns, 'get', 'leases', '-o', 'json'))
namespaces = json.loads(kube('get', 'namespaces', '-l', 'labweaver.io/project-id=' + project, '-o', 'json'))['items']
result['namespaces'] = []
for namespace in namespaces:
    name = namespace['metadata']['name']
    if not name.startswith('lw-dev-p-') or namespace['metadata']['labels'].get('labweaver.io/stage') != 'dev':
        raise RuntimeError('diagnostic refused a foreign-stage namespace')
    result['namespaces'].append({'namespace': namespace, 'objects': json.loads(kube('-n', name, 'get', 'statefulsets,persistentvolumeclaims,pods,events', '-o', 'json'))})
worker_logs = kube('-n', ns, 'logs', '-l', 'app=resource-worker', '--all-containers=true', '--since-time=' + args.since, '--tail=-1')
result['workerLog'] = save('resource-worker-' + resource + '.log', worker_logs)
path = save('resource-diagnostics-' + resource + '.json', result)
body = result['resource']['body']
print(json.dumps({'evidence': path, 'resourceId': resource, 'resourceHttp': result['resource']['httpStatus'], 'status': body.get('status'), 'conditions': body.get('conditions'), 'lastObservedAt': body.get('lastObservedAt'), 'operationIds': list(result['operations']), 'projectNamespaces': [item['namespace']['metadata']['name'] for item in result['namespaces']]}))
