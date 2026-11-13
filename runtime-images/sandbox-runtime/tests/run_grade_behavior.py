#!/usr/bin/env python3
"""Run grade PID1 success/failure/isolation/descendant cleanup in Docker."""
from datetime import datetime, timedelta, timezone
from pathlib import Path
import subprocess
import sys
import tempfile
import time
import os
import uuid
import io
import json
import tarfile

# usage: run_grade_behavior.py <image> [toolbox volume]. With a volume (workload images),
# lw-runtime comes from the read-only toolbox mount; grader-reference bundles its own.
image = sys.argv[1] if len(sys.argv) > 1 else 'labweaver-grader-reference:e1'
toolbox = ['--mount', f'type=volume,src={sys.argv[2]},dst=/opt/labweaver,readonly'] if len(sys.argv) > 2 else []
runtime = '/opt/labweaver/bin/lw-runtime' if toolbox else 'lw-runtime'
script = Path(__file__).with_name('grade_behavior.py').resolve()
for mode, expected in [('success',0),('failure',7),('outlives',0)]:
    name = 'lw-grade-test-' + uuid.uuid4().hex[:12]
    with tempfile.TemporaryDirectory(prefix='lw-grade-test-') as work:
        expiry = (datetime.now(timezone.utc) + timedelta(seconds=90)).isoformat().replace('+00:00','Z')
        # Like a PVC subPath (not tempfile's 0700): the root grader holds no DAC capabilities.
        os.chmod(work, 0o755)
        try:
            subprocess.run(['docker','run','--detach','--name',name,'--label','labweaver.io/test=sandbox-runtime',
                '--cap-drop=ALL','--cap-add=SETUID','--cap-add=SETGID','--cap-add=KILL','--cap-add=CHOWN',
                '--security-opt=no-new-privileges:true','--env','LW_MAX_EXPIRES_AT='+expiry,
                '--env','LW_POD_UID='+str(uuid.uuid4()),*toolbox,
                '--mount',f'type=bind,src={work},dst=/workspace',
                '--mount',f'type=bind,src={script},dst=/opt/grade-behavior.py,readonly',
                '--entrypoint',runtime,image,'grade','--','python3','/opt/grade-behavior.py',mode],check=True)
            result = subprocess.run(['docker','wait',name],check=True,capture_output=True,text=True,timeout=45)
            assert int(result.stdout.strip()) == expected, result
            copied = subprocess.run(['docker','cp',name+':/grader/results/.lw-grader-complete.json','-'],check=True,capture_output=True,timeout=10)
            with tarfile.open(fileobj=io.BytesIO(copied.stdout)) as archive:
                marker = json.load(archive.extractfile(archive.getmembers()[0]))
            assert marker['version'] == '1' and marker['exitCode'] == expected, marker
            if mode == 'outlives':
                heartbeat = Path(work)/'heartbeat'
                before = heartbeat.read_bytes()
                time.sleep(.2)
                assert heartbeat.read_bytes() == before, 'student still writes after grader completion'
        finally:
            subprocess.run(['docker','logs',name],check=True)
            subprocess.run(['docker','rm','--force',name],check=True)
            # serve chowns /workspace to UID1000; give the bind mount back to the host user.
            subprocess.run(['docker','run','--rm','--entrypoint','chown','--mount',f'type=bind,src={work},dst=/w',
                image,'-R',f'{os.getuid()}:{os.getgid()}','/w'],check=True)
print('Grade lifecycle Docker/runc checks passed; not gVisor/cluster acceptance')
