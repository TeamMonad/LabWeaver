#!/usr/bin/env -S python3 -I
"""Verify the applied V0 portal and TLS/OIDC boundary without logging cookies or state."""
import json
import os
import ssl
import subprocess
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent))
from cluster_site import load_file

stage = os.environ.get('LABWEAVER_STAGE')
if stage not in ('dev', 'test'):
    raise SystemExit('full deployment verification is restricted to dev/test')
ns = 'lw-' + stage
site = load_file(os.environ['LABWEAVER_BOOTSTRAP_VARS'])
base = site.portal_url(stage)

class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        return None

opener = urllib.request.build_opener(urllib.request.ProxyHandler({}), urllib.request.HTTPSHandler(context=ssl.create_default_context()), NoRedirect())
def get(path):
    try:
        response = opener.open(base + path, timeout=30)
    except urllib.error.HTTPError as response:
        with response:
            return response.code, response.headers, response.read(1024 * 1024)
    with response:
        return response.status, response.headers, response.read(1024 * 1024)

status, _, page = get('/')
if status != 200 or b'<html' not in page.lower():
    raise RuntimeError('valid-TLS portal did not return the real application document')
# Browsers negotiate HTTP/2, where the host arrives as :authority, not Host; urllib
# only speaks HTTP/1.1, so curl (system CA, no proxy) proves the h2 path separately.
for path in ('/', '/runtime-config.json'):
    h2 = subprocess.run(['curl', '--http2', '--fail', '-sS', '--noproxy', '*', '--max-time', '30', '-o', '/dev/null', '-w', '%{http_version} %{http_code}', base + path], capture_output=True, text=True)
    if h2.returncode != 0 or h2.stdout.strip() != '2 200':
        raise RuntimeError('portal ' + path + ' over HTTP/2 returned ' + (h2.stdout.strip() or 'no response') + ': ' + h2.stderr.strip()[:200])
status, headers, body = get('/runtime-config.json')
if status != 200 or json.loads(body).get('features') != 'sandbox':
    raise RuntimeError('runtime config is not the deployed sandbox feature set')
status, headers, _ = get('/auth/login')
target = urllib.parse.urlsplit(headers.get('Location', ''))
if status not in (302, 303, 307) or target.scheme != 'https' or target.hostname != site.keycloak or target.path != '/realms/' + ns + '/protocol/openid-connect/auth':
    raise RuntimeError('OIDC login did not redirect to the correct Keycloak realm')
apps = {'resource-service', 'resource-worker', 'sandbox-service', 'supervisor-service', 'access-gateway', 'web'}
raw = subprocess.check_output(['kubectl', '--kubeconfig', os.environ['KUBECONFIG'], '-n', ns, 'get', 'pods', '-l', 'app in (' + ','.join(sorted(apps)) + ')', '-o', 'json'], stderr=subprocess.DEVNULL)
pods = [pod for pod in json.loads(raw)['items'] if not pod['metadata'].get('deletionTimestamp')]
observed = {pod['metadata']['labels']['app'] for pod in pods}
if observed != apps or not all(any(c['type'] == 'Ready' and c['status'] == 'True' for c in pod.get('status', {}).get('conditions', [])) for pod in pods):
    raise RuntimeError('not all deployed application Pods are Ready')
print(json.dumps({'stage': stage, 'portalHttp': 200, 'tlsVerified': True, 'features': 'sandbox', 'oidcStatus': status, 'oidcOrigin': target.scheme + '://' + target.netloc, 'oidcPath': target.path, 'pods': [{'name': p['metadata']['name'], 'uid': p['metadata']['uid'], 'ready': True, 'imageIDs': [c.get('imageID') for c in p['status']['containerStatuses']]} for p in pods]}))
