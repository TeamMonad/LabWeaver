#!/usr/bin/env python3
"""Collect Cargo's actual executables and libtest inventory, never guess hashed paths."""
import json
from pathlib import Path
import subprocess
import sys

metadata = json.loads(subprocess.check_output(['cargo', 'metadata', '--no-deps', '--format-version=1', '--locked'], text=True))
packages = {package['id']: package['name'] for package in metadata['packages']}
executables = {}
for line in Path(sys.argv[1]).read_text().splitlines():
    event = json.loads(line)
    if event.get('reason') == 'compiler-artifact' and event.get('profile', {}).get('test') and event.get('executable'):
        binary = event['executable']
        listed = subprocess.check_output([binary, '--list', '--format', 'terse'], text=True)
        tests = [line.removesuffix(': test') for line in listed.splitlines() if line.endswith(': test')]
        if tests:
            executables[binary] = {'packageId': event['package_id'], 'package': packages[event['package_id']], 'target': event['target']['name'], 'tests': tests}
if not executables:
    raise SystemExit('Cargo produced no test inventory')
Path('/workspace/containers/test-inventory.json').write_text(json.dumps(executables, indent=2))
