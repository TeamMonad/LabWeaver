#!/usr/bin/env python3
"""Offline v3 deployment syntax checks. Never contacts Kubernetes or executes business tests."""
import ast
import json
import os
from pathlib import Path
import shlex
import subprocess
import sys
import tempfile

import yaml

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / 'deploy'))
from cluster_site import Site

# Placeholder site (example.edu) so offline renders exercise the required site values.
example_site = Site(yaml.safe_load((ROOT / 'deploy/site.example.yaml').read_text()))
site_dir = Path(tempfile.mkdtemp(prefix='lw-check-site-'))
# Same roles path xtask bootstrap sets; collections come from the controller's normal search path.
environment = {**os.environ, 'ANSIBLE_YAML_FILENAME_EXT': '.yaml,.yml,.json,.example', 'ANSIBLE_ROLES_PATH': str(ROOT / 'deploy/ansible/roles')}

for path in sorted([*ROOT.glob('deploy/*.py'), *ROOT.glob('deploy/ansible/files/v3-*.py'), *ROOT.glob('containers/cluster*.py')]):
    ast.parse(path.read_text(), filename=str(path))
print('Python deployment/runner syntax: passed', flush=True)

commands = []
for stage in ('dev', 'test', 'prod'):
    for chart in ('labweaver-foundation', 'labweaver'):
        profile = 'deploy/profiles/' + stage + '.yaml'
        directory = 'deploy/helm/' + chart
        site_values = site_dir / (stage + '.json')
        site_values.write_text(json.dumps(example_site.chart_values(stage)))
        commands.append(['helm', 'lint', directory, '--values', profile, '--values', str(site_values)])
        commands.append(['helm', 'template', chart, directory, '--namespace', 'lw-' + stage, '--values', profile, '--values', str(site_values)])
for playbook in ('82-public-ingress.yml', '95-harbor.yml', 'v3-bootstrap.yml', 'v3-node-prerequisites.yml', 'v3-vfio-prepare.yml'):
    commands.append(['ansible-playbook', '--syntax-check', '-i', 'deploy/ansible/inventories/v3/hosts.yaml.example', 'deploy/ansible/playbooks/' + playbook, '--extra-vars', 'stage=dev'])
for argv in commands:
    print('+ ' + shlex.join(argv), flush=True)
    result = subprocess.run(argv, cwd=ROOT, env=environment, text=True, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    if result.returncode:
        print(result.stdout)
        print(result.stderr)
        raise SystemExit(result.returncode)
    print('passed', flush=True)
print('12 Helm profile checks and 5 Ansible syntax checks passed; no cluster mutation performed.')
print('Business image references are deliberately unset in static profiles; exercise populated image manifests after the real integrated build.')
