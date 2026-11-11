#!/usr/bin/env -S python3 -I
"""Collect stage Job evidence without putting migration credentials in terminal output."""
import argparse
import base64
import json
import os
from pathlib import Path
import re
import subprocess
import urllib.parse

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('--stage', choices=('dev', 'test'), required=True)
parser.add_argument('--job', required=True)
parser.add_argument('--output-dir', type=Path, required=True)
args = parser.parse_args()
ns = 'lw-' + args.stage
if not args.job.startswith(ns + '-') or not re.fullmatch('[a-z0-9-]+', args.job):
    raise SystemExit('explicit stage Job name required')
if not args.output_dir.is_absolute() or args.output_dir.is_symlink() or args.output_dir.stat().st_mode & 0o077:
    raise SystemExit('protected absolute output directory required')

def kube(*words):
    return subprocess.check_output(['kubectl', '--kubeconfig', os.environ['KUBECONFIG'], '-n', ns, *words], stderr=subprocess.DEVNULL)

def save(name, data):
    path = args.output_dir / name
    descriptor = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
    with os.fdopen(descriptor, 'wb') as output:
        output.write(data)
    os.chmod(path, 0o600)
    return str(path)

pods = json.loads(kube('get', 'pods', '-l', 'job-name=' + args.job, '-o', 'json'))['items']
secret = json.loads(kube('get', 'secret', 'lw-migration-database', '-o', 'json'))
redactions = []
for encoded in secret['data'].values():
    value = base64.b64decode(encoded).decode()
    redactions.append(value)
    password = urllib.parse.urlsplit(value).password
    if password:
        redactions.extend([password, urllib.parse.unquote(password)])
for pod in pods:
    name = pod['metadata']['name']
    logs = kube('logs', name, '--all-containers=true').decode(errors='replace')
    raw = save(name + '.log', logs.encode())
    for value in sorted(set(redactions), key=len, reverse=True):
        if value:
            logs = logs.replace(value, '[REDACTED]')
    redacted = save(name + '-redacted.log', logs.encode())
    print(json.dumps({'pod': name, 'podUid': pod['metadata']['uid'], 'phase': pod['status']['phase'], 'containers': [{'name': item['name'], 'imageID': item.get('imageID'), 'state': item['state']} for item in pod['status'].get('containerStatuses', [])], 'protectedLog': raw, 'redactedLog': redacted}))
